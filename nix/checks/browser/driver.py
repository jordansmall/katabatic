"""Drives the Dashboard in headless Chromium over fixture State roots.

Each test is a function taking a Harness; failures print and exit non-zero.
Run with KATABATIC_DASHBOARD naming the katabatic-dashboard program and KATABATIC_DESCRIPTION
naming the fixture description, and KATABATIC_DURATIONS the table of duration cases.
"""

import fcntl
import json
import os
import re
import select
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import traceback
from datetime import datetime, timedelta, timezone
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

SERVE_TIMEOUT_SECONDS = 30

# The schema of src/events_database.rs as of migration 2, without migration 3's indexes. The read
# model opens the file read-only and needs only the two views, not the current user_version.
# Keep in step with MIGRATIONS and VIEWS there.
EVENTS_SCHEMA = """
CREATE TABLE events (
    id TEXT NOT NULL PRIMARY KEY, at TEXT NOT NULL, kind TEXT NOT NULL, project TEXT,
    slot INTEGER, child_id TEXT, child INTEGER, event TEXT NOT NULL
);
CREATE TABLE children (
    id TEXT NOT NULL PRIMARY KEY, number INTEGER, project TEXT, kind TEXT, slot INTEGER,
    model_account TEXT, pin TEXT, spindrift_version TEXT, configuration_revision TEXT,
    state TEXT NOT NULL, not_started_why TEXT, not_started_error TEXT, started_at TEXT,
    claimed_at TEXT, ended_at TEXT, issue TEXT, record_id TEXT, exit TEXT, code INTEGER,
    signal INTEGER, reason TEXT, time_limit_seconds INTEGER, stopped_on_request INTEGER,
    outcome TEXT, note TEXT, why TEXT, recover TEXT, pr_url TEXT, pr_merged_at TEXT,
    child_log TEXT, pass_logs TEXT NOT NULL DEFAULT '[]', limit_waits INTEGER NOT NULL DEFAULT 0,
    adopted INTEGER NOT NULL DEFAULT 0, ended_by TEXT
);
CREATE VIEW events_v1 AS
    SELECT id, at, kind, project, slot, child_id, child, event FROM events;
CREATE VIEW children_v1 AS
    SELECT id, number, project, kind, slot, model_account, pin, spindrift_version,
           configuration_revision, state, not_started_why, not_started_error,
           started_at, claimed_at, ended_at,
           CAST(strftime('%s', ended_at) AS INTEGER)
               - CAST(strftime('%s', started_at) AS INTEGER) AS seconds,
           issue, record_id, exit, code, signal, reason, time_limit_seconds,
           stopped_on_request, outcome, note, why, recover, pr_url, pr_merged_at,
           child_log, pass_logs, limit_waits, adopted, ended_by
    FROM children;
PRAGMA user_version = 2;
"""


class StateRoot:
    """A fixture State root, rewritten between refreshes to take and free Slots."""

    def __init__(self, path):
        self.path = Path(path)
        self.write_status(size=2)
        self.events = sqlite3.connect(self.path / "katabatic.db", isolation_level=None)
        self.events.executescript(EVENTS_SCHEMA)

    def write_status(self, size, busy=(), children=(), projects=(), at="2026-01-02T03:04:05Z"):
        """`at` is when Katabatic wrote the file. `busy` maps a Slot number to (project, child number); `children` are status.json
        Child entries, e.g. {"slot": 0, "project": "demo", "child": 1, "started": "..."};
        `projects` are its Project entries, e.g. {"name": "demo", "pause": {"ends": "..."}}. The Live view does not read a pause
        from here but from the pause file (`write_pause`); the Ledger still does."""
        slots = [
            {"slot": n, "state": "busy", "project": busy[n][0], "child": busy[n][1]}
            if n in busy
            else {"slot": n, "state": "free", "project": None, "child": None}
            for n in range(size)
        ]
        document = {
            "schema": 1,
            "at": at,
            "katabatic": {},
            "pool": {"size": size, "slots": slots},
            "children": list(children),
            "leftovers": [],
            "projects": list(projects),
        }
        # Renamed into place so a refresh never reads half a file.
        temporary = self.path / "status.json.tmp"
        temporary.write_text(json.dumps(document))
        temporary.rename(self.path / "status.json")

    def write_pause(self, name, ends):
        """Pauses Project `name` until `ends` (a datetime) as the Dashboard and `katabatic pause` do: its pause file, which the
        Live view reads itself, so no status write is needed."""

        def stamp(time):
            return time.strftime("%Y-%m-%dT%H:%M:%SZ")

        directory = self.path / "projects" / name
        directory.mkdir(parents=True, exist_ok=True)
        (directory / "pause.json").write_text(
            json.dumps(
                {
                    "schema": 1,
                    "made": stamp(datetime.now(timezone.utc)),
                    "origin": {"via": "cli", "user": "someone"},
                    "ends": stamp(ends),
                }
            )
        )

    def remove_pause(self, name):
        """Resumes Project `name`, as `katabatic resume` does."""
        (self.path / "projects" / name / "pause.json").unlink()

    def insert_child(self, **columns):
        """A row of the Events database's children table; `id` and `state` are required."""
        names = ", ".join(columns)
        marks = ", ".join("?" for _ in columns)
        self.events.execute(
            f"INSERT INTO children ({names}) VALUES ({marks})", tuple(columns.values())
        )

    def insert_event(self, **columns):
        """A row of the Events database's events table; `id`, `at`, `kind` and `event` (the JSON
        line) are required."""
        names = ", ".join(columns)
        marks = ", ".join("?" for _ in columns)
        self.events.execute(
            f"INSERT INTO events ({names}) VALUES ({marks})", tuple(columns.values())
        )

    def insert_note(self, id, at, **fields):
        """A note event, its line carrying `fields` as detail."""
        line = {"schema": 1, "event": "note", "at": at, **fields}
        self.insert_event(id=id, at=at, kind="note", event=json.dumps(line))

    def end_child(self, id, **columns):
        """Finishes the children row `id`, setting `columns` such as ended_at and outcome."""
        assignments = ", ".join(f"{name} = ?" for name in columns)
        self.events.execute(
            f"UPDATE children SET {assignments} WHERE id = ?", (*columns.values(), id)
        )

    def write_log(self, name, text):
        """Creates the log file `name` under the State root with `text`; returns its path, to be
        named by a children row (the Dashboard serves only logs the Events database names)."""
        path = self.path / name
        path.write_text(text)
        return path


class Harness:
    def __init__(self, browser, program, scratch):
        self.browser = browser
        self.program = program
        self.scratch = Path(scratch)
        self.processes = []
        self.contexts = []

    def state_root(self, name):
        path = self.scratch / name
        path.mkdir()
        return StateRoot(path)

    def applied_build(self, state_root, request_max_age=None):
        """Gives `state_root` an Applied build holding the fixture description, which names the
        Project `demo`; returns the description's path, for `serve`. Pausing reads its limits there.
        `request_max_age` replaces the seconds the description gives a Request to be answered."""
        build = state_root.path.parent / (state_root.path.name + "-build")
        build.mkdir()
        description = build / "description.json"
        shutil.copy(os.environ["KATABATIC_DESCRIPTION"], description)
        if request_max_age is not None:
            # The copy keeps the store's read-only mode.
            document = json.loads(description.read_text())
            document["host"]["requests"]["maxAge"] = request_max_age
            description.unlink()
            description.write_text(json.dumps(document))
        (state_root.path / "applied").symlink_to(build)
        return description

    def serve(self, state_root, description=None):
        """Starts the Dashboard over `state_root`; returns its base URL. A `description` is what
        turns the Project actions on."""
        flags = ["--description", description] if description else []
        process = subprocess.Popen(
            [self.program, *flags, "--state-root", state_root.path, "--listen", "127.0.0.1:0"],
            stdout=subprocess.PIPE,
            text=True,
        )
        self.processes.append(process)
        # A bounded wait, so a Dashboard that never serves fails the test rather than hanging it.
        ready, _, _ = select.select([process.stdout], [], [], SERVE_TIMEOUT_SECONDS)
        if not ready:
            raise RuntimeError(
                f"no serving line from the Dashboard within {SERVE_TIMEOUT_SECONDS} seconds"
            )
        line = process.stdout.readline().strip()
        prefix = "katabatic-dashboard: serving "
        if not line.startswith(prefix):
            raise RuntimeError(f"no serving line from the Dashboard, got {line!r}")
        return "http://" + line[len(prefix):]

    def serve_with_actions(self, state_root):
        """Starts the Dashboard with the Project actions on, which still answers the Ledger with
        the server's own page; with them off `/` is the app's."""
        return self.serve(state_root, self.applied_build(state_root))

    def page(self, width, reduced_motion=True, timezone_id=None):
        """A page in a fresh context. It stays visible, as the Ledger pauses refreshes while hidden.
        `timezone_id` is the browser's time zone, an IANA name; the machine's when absent."""
        context = self.browser.new_context(
            viewport={"width": width, "height": 700},
            reduced_motion="reduce" if reduced_motion else "no-preference",
            timezone_id=timezone_id,
        )
        self.contexts.append(context)
        return context.new_page()

    def close(self):
        # Each context keeps its renderer processes; left open, the run runs out of processes once the suite grows.
        for context in self.contexts:
            context.close()
        for process in self.processes:
            process.terminate()
            process.wait()


def without_tz(href):
    """`href` less its `tz=` query segments, as the script's own comparison drops them."""
    path, _, query = href.partition("?")
    rest = [s for s in query.split("&") if s and not s.startswith("tz=")]
    return path + "?" + "&".join(rest) if rest else path


def record_fades(page):
    """Records every animation that starts on a keyed card or row, from before the page's own
    scripts run. A fade lasts 150 ms, too short to poll for; read the record with `fades`."""
    page.add_init_script(
        """
        window.__fades = [];
        document.addEventListener('animationstart', (e) => {
            const el = e.target;
            if (!el.dataset || el.dataset.key === undefined) return;
            window.__fades.push({
                key: el.dataset.key,
                part: el.closest('section[data-part]')?.dataset.part ?? null,
                name: e.animationName,
            });
        }, true);
        """
    )


def fades(page):
    return page.evaluate("window.__fades")


def record_departures(page):
    """Records, in order and with times, when a keyed card's animation starts and ends and when a
    keyed card is taken out of its list, from before the page's own scripts run. Read it with
    `departures`."""
    page.add_init_script(
        """
        window.__departures = [];
        const note = (event, el, name) => window.__departures.push({
            event, name,
            key: el.dataset.key,
            part: el.closest('section[data-part]')?.dataset.part ?? null,
            index: [...el.parentElement.children].indexOf(el),
            at: performance.now(),
        });
        for (const event of ['animationstart', 'animationend']) {
            document.addEventListener(event, (e) => {
                if (e.target.dataset && e.target.dataset.key !== undefined) note(event, e.target, e.animationName);
            }, true);
        }
        document.addEventListener('DOMContentLoaded', () => {
            new MutationObserver((records) => {
                for (const record of records) {
                    for (const el of record.removedNodes) {
                        if (el.dataset && el.dataset.key !== undefined && !el.isConnected) {
                            window.__departures.push({
                                event: 'removed', name: null, key: el.dataset.key,
                                part: record.target.closest('section[data-part]')?.dataset.part ?? null,
                                index: null, at: performance.now(),
                            });
                        }
                    }
                }
            }).observe(document.body, { childList: true, subtree: true });
        });
        """
    )


def departures(page):
    return page.evaluate("window.__departures")


def test_the_ledger_loads_at_320_pixels_with_reduced_motion(harness):
    root = harness.state_root("smoke")
    url = harness.serve(root)
    page = harness.page(width=320)
    page.goto(url + "/")
    headline = page.locator('section[data-part="headline"] p').inner_text()
    assert headline == "All two slots are free.", headline
    slots = page.locator('section[data-part="slots"] li').count()
    assert slots == 2, f"{slots} Slots shown"
    assert page.evaluate("matchMedia('(prefers-reduced-motion: reduce)').matches")
    assert page.evaluate("innerWidth") == 320


def test_a_slot_taken_between_refreshes_shows_without_a_reload(harness):
    root = harness.state_root("taken")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/")
    page.evaluate("window.__loaded = true")
    headline = page.locator('section[data-part="headline"] p')
    assert headline.inner_text() == "All two slots are free."

    root.write_status(size=2, busy={0: ("demo", 1)})

    # The app polls the Live view, so the change arrives within the timeout.
    expect(headline).to_have_text("One of two slots in use.", timeout=10_000)
    assert page.locator('section[data-part="slots"] li', has_text="free").count() == 1
    assert page.evaluate("window.__loaded === true"), "the page reloaded"


def test_the_apps_ledger_has_one_top_level_heading_and_named_sections_at_320_pixels(harness):
    root = harness.state_root("ledger-outline")
    log = root.write_log("demo-1.log", "a line\n")
    running_child(root, child_log=str(log))
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(
        size=2, busy={0: ("demo", 1)}, children=[running], projects=[{"name": "demo"}]
    )
    seeded_history(root, 2)
    url = harness.serve(root)
    page = harness.page(width=320)
    refused = watch_for_refusals(page)
    page.goto(url + "/")
    expect(page.locator('section[data-part="running"] li')).to_have_count(1)
    expect(page.locator('section[data-part="history"] li')).to_have_count(2)

    snapshot = page.locator("body").aria_snapshot()
    lines = [line.strip() for line in snapshot.splitlines()]
    top_level = [line for line in lines if re.search(r"\bheading\b.*\[level=1\]", line)]
    assert len(top_level) == 1 and '"Katabatic"' in top_level[0], f"{top_level}\n{snapshot}"
    regions = ("Headline", "Slots", "Projects", "Last 24 hours", "Running", "History")
    for landmark in (*(f'region "{name}"' for name in regions), "banner", "main"):
        assert any(line.startswith(f"- {landmark}") for line in lines), f"no {landmark}\n{snapshot}"

    expect(page.get_by_role("heading", level=1)).to_have_count(1)
    for name in regions:
        expect(page.get_by_role("region", name=name, exact=True)).to_be_attached()
    width = page.evaluate("document.documentElement.scrollWidth")
    assert width <= 320, f"scrolls sideways: scrollWidth {width} > innerWidth 320"
    assert not refused, refused


HISTORY_TIMES = """() => [...document.querySelectorAll('section[data-part="history"] li time')]
    .map((el) => el.getAttribute('datetime'))"""


def test_the_apps_ledger_pages_older_history_in_place(harness):
    root = harness.state_root("ledger-older")
    seeded_history(root, 8)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/?size=3")
    older = page.locator('section[data-part="history"] a[data-older]')
    expect(older).to_have_count(1)
    first = ["2026-01-01T08:30:00Z", "2026-01-01T07:30:00Z", "2026-01-01T06:30:00Z"]
    assert page.evaluate(HISTORY_TIMES) == first
    page.evaluate("window.__marker = 'same document'")

    older.click()
    expect(page).to_have_url(url + f"/?size=3&before={child_id(6)}")
    assert page.evaluate(HISTORY_TIMES) == [
        "2026-01-01T05:30:00Z", "2026-01-01T04:30:00Z", "2026-01-01T03:30:00Z",
    ]
    older.click()
    expect(older).to_have_count(0)
    assert page.evaluate(HISTORY_TIMES) == ["2026-01-01T02:30:00Z", "2026-01-01T01:30:00Z"]
    assert page.evaluate("window.__marker") == "same document", "the page was loaded again"

    page.go_back()
    page.go_back()
    expect(page).to_have_url(url + "/?size=3")
    expect(older).to_have_count(1)
    assert page.evaluate(HISTORY_TIMES) == first
    assert page.evaluate("window.__marker") == "same document", "the page was loaded again"


def test_a_running_cards_link_covers_its_line_and_not_its_peek_in_the_apps_ledger(harness):
    root = harness.state_root("ledger-card-link")
    log = root.write_log("demo-1.log", "first peeked line\nsecond peeked line\n")
    running_child(root, child_log=str(log))
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li')
    peek = card.locator("pre.peek")
    expect(peek).to_contain_text("second peeked line")
    link = card.locator('a[aria-label="Open Child"]')
    expect(link).to_have_attribute("href", "/child/demo-1")

    line, peeked = card.locator(".run-line").bounding_box(), peek.bounding_box()
    # Where the card is hit: the line opens the Child, the peek under it is not a link.
    on_line = card.locator(".run-line").evaluate(
        "el => document.elementFromPoint(el.getBoundingClientRect().left + 2,"
        " el.getBoundingClientRect().top + 2).closest('a')?.getAttribute('href')"
    )
    on_peek = peek.evaluate(
        "el => document.elementFromPoint(el.getBoundingClientRect().left + 2,"
        " el.getBoundingClientRect().top + 2).closest('a')"
    )
    assert on_line == "/child/demo-1", on_line
    assert on_peek is None, "the peek is inside the link"
    assert line["y"] + line["height"] <= peeked["y"] + 1, (line, peeked)


def test_with_actions_off_the_apps_ledger_offers_no_project_controls_and_carries_no_token(harness):
    root = harness.state_root("ledger-no-controls")
    log = root.write_log("demo-1.log", "a line\n")
    running_child(root, child_log=str(log))
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(
        size=2, busy={0: ("demo", 1)}, children=[running], projects=[{"name": "demo"}]
    )
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/")
    projects = page.locator('section[data-part="projects"]')
    expect(projects).to_contain_text("demo")
    expect(projects.locator("button, form, input, select")).to_have_count(0)
    expect(page.locator('section[data-part="running"] li')).to_have_count(1)
    expect(page.locator("main form, main button, main input")).to_have_count(0)
    expect(page.locator('meta[name="katabatic-token"]')).to_have_count(0)
    assert "katabatic-token" not in page.content()


def test_with_actions_off_every_move_to_and_from_the_ledger_is_in_app(harness):
    root = harness.state_root("ledger-moves-actions-off")
    log = root.write_log("demo-1.log", "a line\n")
    running_child(root, child_log=str(log))
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(
        size=2, busy={0: ("demo", 1)}, children=[running], projects=[{"name": "demo"}]
    )
    seeded_history(root, 2)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events")
    feed_has_come(page)
    page.evaluate("window.__marker = 'same document'")

    def stayed(where):
        assert page.evaluate("window.__marker") == "same document", f"{where} loaded the page again"

    def on_the_ledger(where):
        expect(page).to_have_url(url + "/")
        expect(page.locator('section[data-part="running"] li')).to_have_count(1)
        expect(page.locator('section[data-part="history"] li')).to_have_count(2)
        stayed(where)

    def on_the_child(path, where):
        page.wait_for_url(url + path)
        expect(page.locator('section[data-part="child"]')).to_be_visible()
        stayed(where)

    katabatic = page.locator("header nav").get_by_role("link", name="Katabatic", exact=True)

    katabatic.click()
    on_the_ledger("the Katabatic link from Events")
    page.go_back()
    expect(page).to_have_url(url + "/events")
    stayed("Back from the Ledger to Events")
    page.go_forward()
    on_the_ledger("Forward from Events to the Ledger")

    page.locator('section[data-part="running"] a[aria-label="Open Child"]').click()
    on_the_child("/child/demo-1", "a Running card")
    page.go_back()
    on_the_ledger("Back from a Running card's Child")

    page.locator('section[data-part="slots"] li a[href="/child/demo-1"]').click()
    on_the_child("/child/demo-1", "a Slot")
    page.go_back()
    on_the_ledger("Back from a Slot's Child")

    page.locator(f'section[data-part="history"] a[data-open][href="/child/{child_id(2)}"]').first.click()
    on_the_child(f"/child/{child_id(2)}", "a History row")
    page.go_back()
    on_the_ledger("Back from a History row's Child")

    page.locator("header nav").get_by_role("link", name="Projects", exact=True).click()
    page.wait_for_url(url + "/projects")
    expect(page.locator("section[aria-label=\"Pool\"]")).to_be_visible()
    stayed("the Projects link from the Ledger")
    katabatic.click()
    on_the_ledger("the Katabatic link from Projects")

    page.go_back()
    expect(page).to_have_url(url + "/projects")
    stayed("Back from the Ledger to Projects")
    page.go_forward()
    on_the_ledger("Forward from Projects to the Ledger")


def test_back_to_a_ledger_the_server_now_draws_loads_the_page_again(harness):
    root = harness.state_root("ledger-back-after-actions-on")
    seeded_history(root, 2)
    url = harness.serve(root)
    page = harness.page(width=800)
    actions_on = []
    served = []

    def live(route):
        if not actions_on:
            route.continue_()
            return
        # No conditional header, so the Dashboard answers a whole body that can be rewritten.
        headers = {k: v for k, v in route.request.headers.items() if k.lower() != "if-none-match"}
        response = route.fetch(headers=headers)
        body = response.json()
        body["actions"] = True
        reply = {k: v for k, v in response.headers.items() if k.lower() != "content-length"}
        route.fulfill(status=200, headers=reply, body=json.dumps(body))
        served.append(1)

    page.route("**/api/v0/live", live)
    page.goto(url + "/events")
    feed_has_come(page)
    page.evaluate("window.__marker = 'same document'")
    nav = page.locator("header nav")
    nav.get_by_role("link", name="Katabatic", exact=True).click()
    expect(page).to_have_url(url + "/")
    nav.get_by_role("link", name="Events", exact=True).click()
    expect(page).to_have_url(url + "/events")
    assert page.evaluate("window.__marker") == "same document", "the in-app moves loaded the page"

    # The Dashboard restarts with actions on: the server draws `/` itself from here on. A second
    # rewritten answer arriving means the app has taken the first.
    actions_on.append(1)
    for _ in range(100):
        if len(served) >= 2:
            break
        page.wait_for_timeout(100)
    assert len(served) >= 2, "the app was never told actions are on"

    page.go_back()
    expect(page).to_have_url(url + "/")
    page.wait_for_load_state("load")
    assert page.evaluate("window.__marker") is None, "Back to `/` did not load the page again"


def test_focus_stays_on_a_focused_link_through_a_timed_refresh(harness):
    root = harness.state_root("focus")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z",
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=3, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    # The page also refreshes on load, so a first change seen proves a timed refresh has run; only
    # then is focus set. Slots are keyed, so the focused one is left alone and keeps focus.
    root.write_status(size=3, busy={0: ("demo", 1), 1: ("other", 1)}, children=[running])
    slots = page.locator('section[data-part="slots"] li')
    expect(slots.filter(has_text="other")).to_have_count(1, timeout=10_000)

    link = page.locator('section[data-part="slots"] a[href]').first
    href = link.get_attribute("href")
    link.focus()

    root.write_status(
        size=3, busy={0: ("demo", 1), 1: ("other", 1), 2: ("third", 1)}, children=[running]
    )
    expect(slots.filter(has_text="third")).to_have_count(1, timeout=10_000)

    focused = page.evaluate(
        "[document.activeElement.localName, document.activeElement.getAttribute('href')]"
    )
    assert focused == ["a", href], focused


def test_the_open_childs_log_follows_appended_lines(harness):
    root = harness.state_root("follow")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")
    page.locator('section[data-part="slots"] a[href]').click()

    # The Child log is never read as rows, so the open log is the raw `pre`.
    shown = page.locator('section[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("first line")

    with log.open("a") as appended:
        appended.write("second line\nthird line\n")
    expect(shown).to_contain_text("third line", timeout=10_000)
    assert shown.inner_text().startswith("first line\nsecond line"), shown.inner_text()


def seed_history_and_events(root, project):
    """Three ended Children of `project`, each with a PR link and a child-started event."""
    for n in range(1, 4):
        root.insert_child(
            id=f"{project}-{n}", number=n, project=project, kind="issue", slot=0,
            state="ended", started_at=f"2026-01-02T0{n}:00:00Z",
            ended_at=f"2026-01-02T0{n}:30:00Z", outcome="complete", issue=str(200 + n),
            pr_url=f"https://example.com/{project}/pull/{n}",
        )
        line = json.dumps({
            "schema": 1, "at": f"2026-01-02T0{n}:00:00Z", "event": "child-started",
            "project": project, "child": n, "childId": f"{project}-{n}", "issue": str(200 + n),
            "slot": 0, "kind": "work", "childLog": "/nonexistent/child.log",
            "pin": "0123456789abcdef", "spindriftVersion": "1.4.2",
        })
        root.insert_event(
            id=f"event-{n}", at=f"2026-01-02T0{n}:00:00Z", kind="child-started",
            project=project, slot=0, child_id=f"{project}-{n}", child=n, event=line,
        )


def feed_has_come(page):
    """Waits until the Events page has drawn its feed, or the sentence that takes its place; the
    other pages are drawn by the time they load."""
    expect(page.get_by_text("Loading events.")).to_have_count(0)


def test_history_and_events_do_not_scroll_sideways_at_320_pixels(harness):
    root = harness.state_root("narrow")
    seed_history_and_events(root, "a-rather-long-project-name")
    url = harness.serve(root)
    page = harness.page(width=320)
    for path, section in (("/", "history"), ("/events", "events")):
        page.goto(url + path)
        feed_has_come(page)
        rows = page.locator(f'section[data-part="{section}"] li')
        assert rows.count() >= 3, f"{path}: {rows.count()} rows"
        width = page.evaluate("document.documentElement.scrollWidth")
        assert width <= 320, f"{path} scrolls sideways: scrollWidth {width} > innerWidth 320"


# The left edge of each cell of a row: one shared value means the cells are stacked in one column.
CELL_LEFTS = """row => [...row.querySelectorAll(':scope > div > *')]
  .map(cell => Math.round(cell.getBoundingClientRect().left))"""


def test_a_project_filtered_history_stacks_its_event_rows_at_320_pixels(harness):
    root = harness.state_root("narrow-project-events")
    project = "a-rather-long-project-name"
    seed_history_and_events(root, project)
    # Only a project-filtered History renders these rows.
    at = "2026-01-02T02:15:00Z"
    line = json.dumps({
        "schema": 1, "at": at, "event": "paused", "project": project,
        "ends": "2026-01-02T05:00:00Z",
    })
    root.insert_event(id="paused-1", at=at, kind="paused", project=project, event=line)
    url = harness.serve_with_actions(root)
    page = harness.page(width=320)
    page.goto(f"{url}/?project={project}")
    section = page.locator('section[data-part="history"]')
    event_rows = section.locator("li[data-event]")
    assert event_rows.count() == 1, f"{event_rows.count()} project event rows"
    lefts = event_rows.first.evaluate(CELL_LEFTS)
    assert len(lefts) == 3 and len(set(lefts)) == 1, f"event row cells not stacked: lefts {lefts}"
    child_rows = section.locator("li:not([data-event])")
    assert child_rows.count() >= 1, "no Child rows rendered to check"
    for row in child_rows.all():
        lefts = row.evaluate(CELL_LEFTS)
        assert len(set(lefts)) == 1, f"Child row cells not stacked: lefts {lefts}"
    width = page.evaluate("document.documentElement.scrollWidth")
    assert width <= 320, f"scrolls sideways: scrollWidth {width} > innerWidth 320"


def watch_for_refusals(page):
    """Collects, from before the page's own scripts run, what the browser reports as broken:
    uncaught errors and console errors, which is where Chromium reports a Content Security Policy
    refusal. Read the returned list after the page has drawn. The favicon's 404 is the browser's
    own request, not the page's, so it is left out."""
    refused = []
    page.on("pageerror", lambda error: refused.append(f"page error: {error}"))
    page.on(
        "console",
        lambda message: message.type == "error"
        and not message.location.get("url", "").endswith("/favicon.ico")
        and refused.append(message.text),
    )
    return refused


def test_the_events_page_draws_the_feed_in_the_browsers_time_zone(harness):
    root = harness.state_root("events-zone")
    # 15:30 and 01:30 the next day in Kolkata, UTC+5:30: the clock and the day both differ from UTC.
    for id, at in (("box-1", "2026-01-02T10:00:00Z"), ("box-2", "2026-01-02T20:00:00Z")):
        line = json.dumps({
            "schema": 1, "event": "box-built", "at": at, "project": "demo",
            "result": "succeeded", "output": "", "seconds": 3,
        })
        root.insert_event(id=id, at=at, kind="box-built", project="demo", event=line)
    url = harness.serve(root)
    page = harness.page(width=800, timezone_id="Asia/Kolkata")
    refused = watch_for_refusals(page)
    page.goto(url + "/events")

    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(2)
    # The newest first.
    expect(rows.nth(0).locator("[data-sentence]")).to_have_text("Box build succeeded")
    clock = rows.nth(0).locator("time")
    expect(clock).to_have_text("01:30")
    assert clock.get_attribute("datetime") == "2026-01-02T20:00:00Z"
    title = clock.get_attribute("title")
    assert title.startswith("2026-01-03 01:30:00 "), title
    expect(rows.nth(1).locator("time")).to_have_text("15:30")
    headings = page.locator('section[data-part="events"] h3').all_inner_texts()
    assert headings == ["Saturday 3 January", "Friday 2 January"], headings
    assert page.locator("h1").all_inner_texts() == ["Events"]
    assert not refused, refused


LOOKS = (
    "ledger", "solarized", "catppuccin-frappe", "catppuccin-macchiato", "catppuccin-mocha",
    "gruvbox", "tokyo-night", "tokyo-night-storm", "tokyo-night-moon", "dracula", "nord",
    "nord-snow-storm",
)


def root_look(page):
    """What `<html>` carries for the Look and the theme, and the colour scheme the page declares."""
    return page.evaluate(
        """() => ({
            look: document.documentElement.dataset.look ?? null,
            theme: document.documentElement.dataset.theme ?? null,
            scheme: document.querySelector('meta[name="color-scheme"]').content,
        })"""
    )


def test_a_remembered_look_and_theme_are_on_the_root_element_at_the_first_frame(harness):
    root = harness.state_root("remembered-look")
    url = harness.serve(root)
    first = harness.page(width=800)
    first.goto(url + "/events")
    first.evaluate(
        "() => { localStorage.setItem('katabatic.look', 'gruvbox');"
        " localStorage.setItem('katabatic.theme', 'dark'); }"
    )
    # The same context, so the same storage; a fresh page, so the init script sees the first frame.
    page = first.context.new_page()
    page.add_init_script(
        """
        requestAnimationFrame(() => {
            window.__first_frame = {
                look: document.documentElement.dataset.look ?? null,
                theme: document.documentElement.dataset.theme ?? null,
                scheme: document.querySelector('meta[name="color-scheme"]')?.content ?? null,
            };
        });
        """
    )
    refused = watch_for_refusals(page)
    page.goto(url + "/events")
    page.wait_for_function("window.__first_frame !== undefined")
    seen = page.evaluate("window.__first_frame")
    assert seen == {"look": "gruvbox", "theme": "dark", "scheme": "dark"}, seen
    assert not refused, refused


def test_with_nothing_remembered_the_configured_look_applies_and_a_remembered_ledger_beats_it(harness):
    root = harness.state_root("configured-look")
    description = json.loads(Path(os.environ["KATABATIC_DESCRIPTION"]).read_text())
    description["host"]["dashboard"]["look"] = "dracula"
    path = root.path.parent / "configured-look-description.json"
    path.write_text(json.dumps(description))
    url = harness.serve(root, path)
    page = harness.page(width=800)
    page.goto(url + "/events")
    assert root_look(page)["look"] == "dracula", root_look(page)
    page.evaluate("() => localStorage.setItem('katabatic.look', 'ledger')")
    page.reload()
    assert root_look(page)["look"] is None, root_look(page)


def test_a_look_in_the_link_applies_to_that_visit_and_leaves_the_remembered_one(harness):
    root = harness.state_root("look-in-the-link")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events")
    page.evaluate("() => localStorage.setItem('katabatic.look', 'dracula')")
    page.goto(url + "/events?look=nord")
    assert root_look(page)["look"] == "nord", root_look(page)
    assert page.evaluate("localStorage.getItem('katabatic.look')") == "dracula"
    page.goto(url + "/events")
    assert root_look(page)["look"] == "dracula", root_look(page)


def test_the_events_page_does_not_read_the_theme_from_the_query(harness):
    root = harness.state_root("theme-in-the-link")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?theme=dark")
    assert root_look(page) == {"look": None, "theme": None, "scheme": "light dark"}, root_look(page)


def test_choosing_a_look_applies_without_a_page_load_and_a_new_tab_opens_in_it(harness):
    root = harness.state_root("choose-a-look")
    url = harness.serve(root)
    page = harness.page(width=800)
    refused = watch_for_refusals(page)
    page.goto(url + "/events")
    page.evaluate("window.__unloaded = true")

    menu = page.locator('details[data-part="look"]')
    menu.locator("summary").click()
    menu.get_by_role("link", name="Gruvbox").click()

    assert root_look(page)["look"] == "gruvbox", root_look(page)
    assert page.evaluate("window.__unloaded") is True, "the page loaded again"
    assert page.evaluate("localStorage.getItem('katabatic.look')") == "gruvbox"
    expect(menu.get_by_role("link", name="Gruvbox")).to_have_attribute("aria-current", "true")
    expect(menu.locator("summary")).to_have_text("Look: Gruvbox")
    assert menu.evaluate("(d) => d.open"), "the menu closed after a choice"

    other = page.context.new_page()
    other_refused = watch_for_refusals(other)
    other.goto(url + "/events")
    assert root_look(other)["look"] == "gruvbox", root_look(other)
    assert not refused and not other_refused, (refused, other_refused)


def test_a_modified_click_on_a_look_follows_the_link_and_leaves_this_page_and_the_choice(harness):
    root = harness.state_root("modified-click-on-a-look")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events")
    page.evaluate("window.__unloaded = true")

    menu = page.locator('details[data-part="look"]')
    menu.locator("summary").click()
    with page.context.expect_page() as opened:
        menu.get_by_role("link", name="Gruvbox").click(modifiers=["Control"])
    other = opened.value
    other.wait_for_load_state()

    assert other.url == url + "/events?look=gruvbox", other.url
    assert root_look(other)["look"] == "gruvbox", root_look(other)
    assert root_look(page)["look"] is None, root_look(page)
    assert page.evaluate("window.__unloaded") is True, "the page loaded again"
    assert page.evaluate("localStorage.getItem('katabatic.look')") is None


def test_the_theme_switch_cycles_in_place_and_a_new_tab_opens_in_the_theme(harness):
    root = harness.state_root("choose-a-theme")
    url = harness.serve(root)
    page = harness.page(width=800)
    refused = watch_for_refusals(page)
    page.goto(url + "/events")
    page.evaluate("window.__unloaded = true")

    switch = page.locator('[data-part="theme"] a')
    expect(switch).to_have_attribute("aria-label", "Theme: Auto. Switch to Light")
    switch.click()
    assert root_look(page) == {"look": None, "theme": "light", "scheme": "light"}, root_look(page)
    assert page.evaluate("localStorage.getItem('katabatic.theme')") == "light"
    expect(switch).to_have_attribute("aria-label", "Theme: Light. Switch to Dark")
    assert page.evaluate("window.__unloaded") is True, "the page loaded again"

    other = page.context.new_page()
    other.goto(url + "/events")
    assert root_look(other)["theme"] == "light", root_look(other)

    switch.click()
    expect(switch).to_have_attribute("aria-label", "Theme: Dark. Switch to Auto")
    assert root_look(page)["theme"] == "dark", root_look(page)
    switch.click()
    expect(switch).to_have_attribute("aria-label", "Theme: Auto. Switch to Light")
    assert root_look(page) == {"look": None, "theme": None, "scheme": "light dark"}, root_look(page)
    assert page.evaluate("localStorage.getItem('katabatic.theme')") is None
    assert page.evaluate("window.__unloaded") is True, "the page loaded again"
    assert not refused, refused


def test_choosing_on_a_look_in_the_link_makes_it_the_readers_choice(harness):
    root = harness.state_root("choose-over-the-link")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events")
    page.evaluate("() => localStorage.setItem('katabatic.look', 'dracula')")
    page.goto(url + "/events?look=nord")
    assert root_look(page)["look"] == "nord", root_look(page)
    page.evaluate("window.__unloaded = true")

    menu = page.locator('details[data-part="look"]')
    menu.locator("summary").click()
    menu.get_by_role("link", name="Gruvbox").click()

    assert page.evaluate("localStorage.getItem('katabatic.look')") == "gruvbox"
    assert root_look(page)["look"] == "gruvbox", root_look(page)
    assert page.evaluate("window.__unloaded") is True, "the page loaded again"
    assert page.evaluate("location.search") == "", page.evaluate("location.search")
    page.reload()
    assert root_look(page)["look"] == "gruvbox", root_look(page)


def test_links_to_pages_not_yet_moved_carry_the_look_and_theme_in_force(harness):
    root = harness.state_root("links-carry-the-choice")
    description = json.loads(Path(os.environ["KATABATIC_DESCRIPTION"]).read_text())
    description["host"]["dashboard"]["look"] = "dracula"
    path = root.path.parent / "links-carry-the-choice-description.json"
    path.write_text(json.dumps(description))
    url = harness.serve(root, path)
    page = harness.page(width=800)
    page.goto(url + "/events")

    def nav_hrefs():
        return page.locator("header nav a").evaluate_all(
            "(as) => as.map((a) => a.getAttribute('href'))"
        )

    assert nav_hrefs() == ["/", "/projects", "/events"], nav_hrefs()
    menu = page.locator('details[data-part="look"]')
    menu.locator("summary").click()
    menu.get_by_role("link", name="Gruvbox").click()
    page.locator('[data-part="theme"] a').click()
    page.locator('[data-part="theme"] a').click()
    expect(page.locator('[data-part="theme"] a')).to_have_attribute(
        "aria-label", "Theme: Dark. Switch to Auto"
    )
    # The Events and Projects pages read the choice from storage, so only the Ledger's link needs it carried.
    assert nav_hrefs() == ["/?look=gruvbox&theme=dark", "/projects", "/events"], nav_hrefs()

    # The configured Look and the Auto theme are what a page without them shows, so they stay out.
    menu.get_by_role("link", name="Dracula").click()
    assert nav_hrefs()[:2] == ["/?theme=dark", "/projects"], nav_hrefs()


def test_with_actions_on_the_projects_page_is_drawn_in_place_like_with_actions_off(harness):
    root = harness.state_root("actions-on-projects-link")
    description = harness.applied_build(root)
    root.write_status(size=1, projects=[{"name": "demo"}])
    url = harness.serve(root, description)
    page = harness.page(width=800)
    page.goto(url + "/events")
    page.evaluate("window.__marker = 'same document'")
    link = page.locator("header nav").get_by_role("link", name="Projects", exact=True)
    assert link.get_attribute("href") == "/projects", link.get_attribute("href")

    link.click()
    page.wait_for_url(url + "/projects")
    expect(page.locator("article#demo")).to_be_visible()
    assert page.evaluate("window.__marker") == "same document", "moving to Projects reloaded the page"

    page.go_back()
    expect(page.locator("h1")).to_have_text("Events")
    page.go_forward()
    expect(page.locator("article#demo")).to_be_visible()
    assert page.evaluate("window.__marker") == "same document", "Back or Forward reloaded the page"


def test_with_actions_on_the_projects_page_offers_check_now_and_try_again_only_to_a_backing_off_project(harness):
    root = harness.state_root("projects-request-controls")
    root.write_status(
        size=1,
        projects=[{"name": "demo"}, {"name": "failing", "backingOff": {"failures": 2, "nextTrial": None}}],
    )
    url = harness.serve(root, harness.applied_build(root))
    page = harness.page(width=800)
    page.goto(url + "/projects")
    demo, failing = page.locator("article#demo"), page.locator("article#failing")
    check = lambda card: card.get_by_role("button", name="Check for work now", exact=True)
    again = lambda card: card.get_by_role("button", name="Try again now", exact=True)
    expect(check(demo)).to_have_count(1)
    expect(check(failing)).to_have_count(1)
    expect(again(failing)).to_have_count(1)
    expect(again(demo)).to_have_count(0)

    # Without actions the page offers none.
    off = harness.serve(root)
    page.goto(off + "/projects")
    expect(demo).to_be_visible()
    expect(page.get_by_role("button", name="Check for work now", exact=True)).to_have_count(0)


def running_katabatic(root):
    """Holds the State root's lock as Katabatic does, so the Dashboard sees it running; lasts as long as the returned file is open."""
    lock = (root.path / "katabatic.lock").open("w")
    fcntl.lockf(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    return lock


def answer_request(root, id, answer, **fields):
    """Records Katabatic's answer to the Request `id`, as it writes it to the Events database: `answer` is
    request-accepted or request-refused, and `fields` (such as reason) are the event's own."""
    line = {
        "schema": 1, "event": answer, "at": "2026-01-02T03:05:00Z", "request": id,
        "kind": "check-now", "target": "demo", "origin": {"via": "dashboard", "user": None}, **fields,
    }
    root.insert_event(id=f"answer-{id}", at=line["at"], kind=answer, event=json.dumps(line))


def test_check_now_turns_into_a_pending_mark_at_once_then_shows_taken_up_without_changing_the_card(harness):
    root = harness.state_root("projects-check-now")
    root.write_status(size=1, projects=[{"name": "demo"}])
    lock = running_katabatic(root)
    url = harness.serve(root, harness.applied_build(root))
    page = harness.page(width=800)
    page.goto(url + "/projects")
    card = page.locator("article#demo")
    check = card.get_by_role("button", name="Check for work now", exact=True)
    mark = card.get_by_role("status")
    state = card.locator("h2 [data-tone]")
    expect(state).to_have_text("idle")
    expect(mark).to_have_text("")
    page.evaluate("window.__marker = 'same document'")

    with page.expect_response("**/api/v0/check-now") as sent:
        check.click()
    # At once: the mark is there, which is announced as it is put there, and the control stays where it is, unavailable.
    expect(check).to_have_attribute("aria-disabled", "true")
    expect(mark).not_to_have_text("")
    expect(mark).to_have_text(re.compile(r"Waiting for Katabatic to take it up"))
    expect(state).to_have_text("idle")

    answer_request(root, sent.value.json()["id"], "request-accepted")
    expect(mark).to_have_text("Katabatic took up the request to check demo for work now.", timeout=5_000)
    expect(state).to_have_text("idle")
    # Settled: the control is available again beside the mark.
    expect(check).not_to_have_attribute("aria-disabled", "true")
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"
    lock.close()


def test_a_refused_request_shows_its_reason_in_place_and_a_silent_one_goes_stale(harness):
    root = harness.state_root("projects-request-refused")
    root.write_status(size=1, projects=[{"name": "demo"}, {"name": "failing", "backingOff": {"failures": 2, "nextTrial": None}}])
    lock = running_katabatic(root)
    url = harness.serve(root, harness.applied_build(root, request_max_age=3))
    page = harness.page(width=800)
    page.goto(url + "/projects")
    card = page.locator("article#demo")
    check = card.get_by_role("button", name="Check for work now", exact=True)
    mark = card.get_by_role("status")

    with page.expect_response("**/api/v0/check-now") as sent:
        check.click()
    expect(mark).to_have_text(re.compile(r"Waiting for Katabatic"))
    snapshot = card.aria_snapshot()
    assert "- status: Request to check demo for work now written. Waiting for Katabatic to take it up." in snapshot, snapshot
    answer_request(root, sent.value.json()["id"], "request-refused", reason="asleep")
    expect(mark).to_have_text(
        "Katabatic refused the request to check demo for work now. The Project is outside its Awake window.",
        timeout=5_000,
    )
    expect(mark).to_have_attribute("data-tone", "warning")
    snapshot = card.aria_snapshot()
    assert "- status: Katabatic refused the request to check demo for work now. The Project is outside its Awake window." in snapshot, snapshot
    expect(check).to_have_count(1)

    # No answer within requests.maxAge (3 seconds here) is stale, which is not a refusal.
    check.click()
    expect(mark).to_have_text(re.compile(r"Waiting for Katabatic"))
    expect(mark).to_have_text(
        "Katabatic did not answer the request to check demo for work now in time. It may not be running; try again.",
        timeout=8_000,
    )
    expect(check).to_have_count(1)
    lock.close()


def pause_card(harness, name, projects=None):
    """The Projects page with actions on, no Katabatic running (pausing needs none); returns (root, url, page, card)."""
    root = harness.state_root(name)
    root.write_status(size=1, projects=projects or [{"name": "demo"}])
    url = harness.serve(root, harness.applied_build(root))
    page = harness.page(width=800)
    page.goto(url + "/projects")
    return root, url, page, page.locator("article#demo")


def paused_until(card):
    """Seconds from now to the time the card's "Paused until" fact names."""
    stamp = card.locator("ul.facts li", has_text="Paused until").locator("time").get_attribute("datetime")
    return datetime.fromisoformat(stamp.replace("Z", "+00:00")).timestamp() - time.time()


def test_pause_with_a_typed_length_shows_paused_as_the_answer_arrives_and_resume_shows_not_paused(harness):
    root, url, page, card = pause_card(harness, "projects-pause-resume")
    page.evaluate("window.__marker = 'same document'")
    length = card.get_by_label("Pause for", exact=True)
    pause = card.get_by_role("button", name="Pause", exact=True)
    expect(card.locator("h2 [data-tone]")).to_have_text("idle")
    length.fill("2h")
    with page.expect_response("**/api/v0/pause"):
        pause.click()
    # As soon as the answer is in, not at the next poll: well under the poll's second.
    expect(card.locator("h2 [data-tone]")).to_have_text("Paused", timeout=700)
    assert 7000 < paused_until(card) <= 7200, paused_until(card)
    resume = card.get_by_role("button", name="Resume", exact=True)
    expect(resume).to_have_count(1)
    expect(card.get_by_label("Pause for", exact=True)).to_have_count(0)
    expect(card.get_by_role("status")).to_have_text("")

    # The polls that follow read the pause file, so they agree with the answer.
    page.wait_for_timeout(3_000)
    expect(card.locator("h2 [data-tone]")).to_have_text("Paused")

    with page.expect_response("**/api/v0/resume"):
        resume.click()
    expect(card.locator("h2 [data-tone]")).to_have_text("idle", timeout=700)
    expect(card.locator("ul.facts li", has_text="Paused until")).to_have_count(0)
    expect(card.get_by_role("button", name="Pause", exact=True)).to_have_count(1)
    # The typed length went with the pause that used it.
    expect(card.get_by_label("Pause for", exact=True)).to_have_value("")
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def hold_answers(page, url_pattern):
    """Holds each POST to `url_pattern` at the browser until `release()`; returns the release."""
    held = []
    page.route(url_pattern, lambda route: held.append(route) if route.request.method == "POST" else route.continue_())

    def release():
        while held:
            held.pop().continue_()

    return release


def test_a_half_typed_pause_length_and_its_focus_survive_several_updates(harness):
    root, url, page, card = pause_card(harness, "projects-pause-typing", [{"name": "demo"}, {"name": "other"}])
    length = card.get_by_label("Pause for", exact=True)
    length.click()
    length.press_sequentially("9")
    page.evaluate("window.__marker = 'same document'")
    # Each write changes the Live view, and the card itself changes with the second: more than three polls in all.
    root.write_status(size=1, projects=[{"name": "demo"}, {"name": "other", "backingOff": {"failures": 1, "nextTrial": None}}])
    page.wait_for_timeout(1_300)
    root.write_status(size=1, projects=[{"name": "demo", "backingOff": {"failures": 2, "nextTrial": None}}, {"name": "other"}])
    expect(card.get_by_role("button", name="Try again now", exact=True)).to_have_count(1, timeout=2_500)
    page.wait_for_timeout(1_500)
    length.press_sequentially("0m")
    expect(length).to_have_value("90m")
    assert page.evaluate("document.activeElement.closest('article')?.id + document.activeElement.tagName") == "demoINPUT"
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_a_bad_pause_length_shows_its_reason_in_place_and_keeps_what_was_typed(harness):
    root, url, page, card = pause_card(harness, "projects-pause-bad-length")
    length = card.get_by_label("Pause for", exact=True)
    length.fill("soon")
    card.get_by_role("button", name="Pause", exact=True).click()
    mark = card.get_by_role("status")
    expect(mark).to_have_text("Could not pause demo. That is not a length: give a whole number of s, m, h or d, like 90m.")
    expect(mark).to_have_attribute("data-tone", "failure")
    expect(length).to_have_value("soon")
    expect(card.locator("h2 [data-tone]")).to_have_text("idle")
    assert not (root.path / "projects" / "demo" / "pause.json").exists()


def test_a_pause_from_a_stale_page_shows_its_reason_in_place(harness):
    root, url, page, card = pause_card(harness, "projects-pause-stale")
    page.route(
        "**/api/v0/pause",
        lambda route: route.continue_(headers={**route.request.headers, "x-katabatic-token": "not-this-pages"}),
    )
    card.get_by_role("button", name="Pause", exact=True).click()
    expect(card.get_by_role("status")).to_have_text("Could not pause demo. This page is out of date. Reload it and try again.")
    expect(card.locator("h2 [data-tone]")).to_have_text("idle")


def test_a_pause_the_dashboard_does_not_answer_says_so_in_place(harness):
    root, url, page, card = pause_card(harness, "projects-pause-no-answer")
    page.route("**/api/v0/pause", lambda route: route.abort())
    card.get_by_role("button", name="Pause", exact=True).click()
    expect(card.get_by_role("status")).to_have_text(
        "Could not pause demo. The Dashboard did not answer. Check that it is still running, then try again."
    )
    expect(card.locator("h2 [data-tone]")).to_have_text("idle")


def test_a_pause_the_dashboard_cannot_write_says_so_in_place(harness):
    root, url, page, card = pause_card(harness, "projects-pause-cannot-write")
    # A file where the Project's state directory belongs fails the write however the check is run, root or not.
    (root.path / "projects").mkdir()
    (root.path / "projects" / "demo").write_text("")
    with page.expect_response("**/api/v0/pause") as sent:
        card.get_by_role("button", name="Pause", exact=True).click()
    assert sent.value.status == 500, sent.value.status
    mark = card.get_by_role("status")
    expect(mark).to_have_text("Could not pause demo. The Dashboard could not write it under the state root.")
    expect(mark).to_have_attribute("data-tone", "failure")
    expect(card.locator("h2 [data-tone]")).to_have_text("idle")
    expect(card.get_by_role("button", name="Pause", exact=True)).to_have_count(1)


def test_a_pause_with_no_description_to_read_its_rules_from_says_so_in_place(harness):
    root, url, page, card = pause_card(harness, "projects-pause-no-description")
    (root.path / "applied").unlink()
    with page.expect_response("**/api/v0/pause") as sent:
        card.get_by_role("button", name="Pause", exact=True).click()
    assert sent.value.status == 409, sent.value.status
    mark = card.get_by_role("status")
    expect(mark).to_have_text("Could not pause demo. The Applied build has no description to read the pause rules from.")
    expect(mark).to_have_attribute("data-tone", "failure")
    expect(card.locator("h2 [data-tone]")).to_have_text("idle")


def test_pending_and_refused_pauses_are_announced_in_the_cards_status_region(harness):
    root, url, page, card = pause_card(harness, "projects-pause-announced")
    release = hold_answers(page, "**/api/v0/pause")
    card.get_by_role("button", name="Pause", exact=True).click()
    expect(card.get_by_role("status")).to_have_text("Pausing demo.")
    snapshot = card.aria_snapshot()
    assert "- status: Pausing demo." in snapshot, snapshot
    assert 'button "Pause" [disabled]' in snapshot, snapshot
    release()
    expect(card.get_by_role("button", name="Resume", exact=True)).to_have_count(1)
    card.get_by_role("button", name="Resume", exact=True).click()
    expect(card.get_by_role("button", name="Pause", exact=True)).to_have_count(1)
    card.get_by_label("Pause for", exact=True).fill("soon")
    card.get_by_role("button", name="Pause", exact=True).click()
    release()
    expect(card.get_by_role("status")).to_contain_text("not a length")
    snapshot = card.aria_snapshot()
    assert "- status: \"Could not pause demo. That is not a length" in snapshot, snapshot


def test_keyboard_focus_stays_on_a_pending_control_and_on_the_one_that_replaces_it(harness):
    root, url, page, card = pause_card(harness, "projects-pause-focus")
    lock = running_katabatic(root)
    focused = lambda: page.evaluate("document.activeElement.getAttribute('aria-label') || document.activeElement.textContent")
    release = hold_answers(page, "**/api/v0/*")

    check = card.get_by_role("button", name="Check for work now", exact=True)
    check.focus()
    page.keyboard.press("Enter")
    expect(card.get_by_role("status")).to_have_text("Asking Katabatic to check demo for work now.")
    assert focused() == "Check for work now", focused()
    release()
    expect(card.get_by_role("status")).to_have_text(re.compile("Waiting for Katabatic"))
    assert focused() == "Check for work now", focused()

    # Enter in the length's input pauses; the input is gone once paused, and focus is then on the button, which is Resume.
    length = card.get_by_label("Pause for", exact=True)
    length.fill("2h")
    page.keyboard.press("Enter")
    expect(card.get_by_role("status")).to_contain_text("Pausing demo.")
    assert focused() == "Pause", focused()
    release()
    expect(card.get_by_role("button", name="Resume", exact=True)).to_have_count(1)
    assert focused() == "Resume", focused()
    lock.close()


def test_a_pause_or_resume_made_elsewhere_shows_within_about_a_second_with_actions_on(harness):
    root, url, page, card = pause_card(harness, "projects-pause-elsewhere")
    # Only the pause file, as the command writes it: Katabatic has not read it, and is not running.
    root.write_pause("demo", datetime.now(timezone.utc) + timedelta(hours=2))
    expect(card.locator("h2 [data-tone]")).to_have_text("Paused", timeout=2_000)
    expect(card.get_by_role("button", name="Resume", exact=True)).to_have_count(1)
    root.remove_pause("demo")
    expect(card.locator("h2 [data-tone]")).to_have_text("idle", timeout=2_000)
    expect(card.get_by_role("button", name="Pause", exact=True)).to_have_count(1)


def test_a_status_katabatic_rewrites_in_a_later_second_without_the_pause_leaves_a_pause_from_the_page_paused(harness):
    root, url, page, card = pause_card(harness, "projects-pause-status-rewritten")
    with page.expect_response("**/api/v0/pause"):
        card.get_by_role("button", name="Pause", exact=True).click()
    expect(card.locator("h2 [data-tone]")).to_have_text("Paused", timeout=700)
    # The pause file holds the pause; a status that does not carry it, written for something else (here a second
    # Project) in a later second than the answer, says nothing about it.
    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    root.write_status(size=1, projects=[{"name": "demo"}, {"name": "other"}], at=now)
    expect(page.locator("article#other")).to_have_count(1, timeout=2_500)
    page.wait_for_timeout(3_500)
    expect(card.locator("h2 [data-tone]")).to_have_text("Paused")
    expect(card.get_by_role("button", name="Resume", exact=True)).to_have_count(1)


def test_a_pause_undone_elsewhere_shows_within_about_a_second_without_a_status_write(harness):
    root, url, page, card = pause_card(harness, "projects-pause-undone-elsewhere")
    with page.expect_response("**/api/v0/pause"):
        card.get_by_role("button", name="Pause", exact=True).click()
    expect(card.locator("h2 [data-tone]")).to_have_text("Paused", timeout=700)
    # Another tab, or `katabatic resume`, removes the pause file; the status is not written again.
    root.remove_pause("demo")
    expect(card.locator("h2 [data-tone]")).to_have_text("idle", timeout=5_000)
    expect(card.get_by_role("button", name="Pause", exact=True)).to_have_count(1)


def test_a_disabled_project_offers_neither_pause_nor_resume(harness):
    root, url, page, card = pause_card(harness, "projects-pause-disabled", [{"name": "demo", "enabled": False}])
    expect(card.locator("h2 [data-tone]")).to_have_text("disabled")
    expect(card.get_by_role("button", name="Pause", exact=True)).to_have_count(0)
    expect(card.get_by_role("button", name="Resume", exact=True)).to_have_count(0)


def test_a_request_asked_while_katabatic_is_not_running_says_so_in_place(harness):
    root = harness.state_root("projects-request-not-running")
    root.write_status(size=1, projects=[{"name": "demo"}])
    url = harness.serve(root, harness.applied_build(root))
    page = harness.page(width=800)
    page.goto(url + "/projects")
    card = page.locator("article#demo")
    card.get_by_role("button", name="Check for work now", exact=True).click()
    expect(card.get_by_role("status")).to_have_text(
        "Could not ask Katabatic to check demo for work now. Katabatic is not running, so nothing can be asked of it."
    )
    expect(card.get_by_role("status")).to_have_attribute("data-tone", "failure")
    expect(card.get_by_role("button", name="Check for work now", exact=True)).to_have_count(1)


def test_every_look_in_every_theme_paints_the_events_page_as_the_server_drew_it(harness):
    root = harness.state_root("look-matrix")
    # The Ledger is still drawn by the server from the query's Look and theme, which the app's
    # pages leave to storage; so it is the reference the app is held to.
    url = harness.serve(root, harness.applied_build(root))
    paint = """() => {
        const body = getComputedStyle(document.body);
        return [body.backgroundColor, body.color, getComputedStyle(document.documentElement).colorScheme];
    }"""
    page = harness.page(width=800)
    drawn = page.context.new_page()
    page.goto(url + "/events")
    for scheme in ("light", "dark"):
        page.emulate_media(color_scheme=scheme)
        drawn.emulate_media(color_scheme=scheme)
        for look in LOOKS:
            for theme in ("auto", "light", "dark"):
                query = "&".join(
                    f"{key}={value}"
                    for key, value in (("look", look), ("theme", theme))
                    if value not in ("ledger", "auto")
                )
                drawn.goto(url + "/" + ("?" + query if query else ""))
                wanted = drawn.evaluate(paint)
                page.evaluate(
                    """([look, theme]) => {
                        localStorage.setItem('katabatic.look', look);
                        if (theme === 'auto') localStorage.removeItem('katabatic.theme');
                        else localStorage.setItem('katabatic.theme', theme);
                    }""",
                    [look, theme],
                )
                page.goto(url + "/events")
                where = f"{look}, {theme}, {scheme} media"
                assert page.evaluate(paint) == wanted, where


def test_the_events_page_has_one_top_level_heading_and_named_sections_at_320_pixels(harness):
    root = harness.state_root("events-outline")
    for id, project, at in (
        ("box-1", "demo", "2026-01-02T10:00:00Z"),
        ("box-2", "another-project", "2026-01-03T20:00:00Z"),
    ):
        line = json.dumps({
            "schema": 1, "event": "box-built", "at": at, "project": project,
            "result": "succeeded", "output": "", "seconds": 3,
        })
        root.insert_event(id=id, at=at, kind="box-built", project=project, event=line)
    url = harness.serve(root)
    page = harness.page(width=320)
    refused = watch_for_refusals(page)
    page.goto(url + "/events")
    feed_has_come(page)
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(2)

    snapshot = page.locator("body").aria_snapshot()
    lines = [line.strip() for line in snapshot.splitlines()]
    top_level = [line for line in lines if re.search(r"\bheading\b.*\[level=1\]", line)]
    assert len(top_level) == 1 and '"Events"' in top_level[0], f"{top_level}\n{snapshot}"
    for landmark in ('region "Events"', 'navigation "Filter events"', "banner", "main"):
        assert any(line.startswith(f"- {landmark}") for line in lines), f"no {landmark}\n{snapshot}"

    expect(page.get_by_role("heading", level=1)).to_have_count(1)
    expect(page.get_by_role("region", name="Events", exact=True)).to_be_visible()
    width = page.evaluate("document.documentElement.scrollWidth")
    assert width <= 320, f"scrolls sideways: scrollWidth {width} > innerWidth 320"
    assert not refused, refused


def test_moving_between_events_and_projects_is_in_place_and_back_and_forward_follow(harness):
    root = harness.state_root("events-projects-move")
    root.write_status(size=1, projects=[{"name": "demo"}])
    box_built(root, "box-1", "2026-01-02T10:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events")
    feed_has_come(page)
    page.evaluate("window.__marker = 'same document'")
    nav = page.locator("header nav")
    focused = "[document.activeElement.localName, document.activeElement.textContent]"

    nav.get_by_role("link", name="Projects", exact=True).click()
    page.wait_for_url(url + "/projects")
    expect(page.locator("article#demo")).to_be_visible()
    expect(nav.get_by_role("link", name="Projects", exact=True)).to_have_attribute("aria-current", "page")
    expect(nav.get_by_role("link", name="Events", exact=True)).not_to_have_attribute("aria-current", "page")
    expect(page.get_by_role("heading", level=1)).to_have_text("Projects")
    expect(page.locator('section[data-part="events"]')).to_have_count(0)
    assert page.evaluate(focused) == ["h1", "Projects"], page.evaluate(focused)
    assert page.evaluate("window.__marker") == "same document", "moving to Projects reloaded the page"

    nav.get_by_role("link", name="Events", exact=True).click()
    page.wait_for_url(url + "/events")
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(1)
    expect(page.get_by_role("heading", level=1)).to_have_text("Events")
    assert page.locator("article#demo").count() == 0
    assert page.evaluate("window.__marker") == "same document", "moving to Events reloaded the page"

    page.go_back()
    page.wait_for_url(url + "/projects")
    expect(page.locator("article#demo")).to_be_visible()
    expect(page.get_by_role("heading", level=1)).to_have_text("Projects")
    page.go_forward()
    page.wait_for_url(url + "/events")
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(1)
    assert page.evaluate("window.__marker") == "same document", "Back or Forward reloaded the page"

    # A card's own links move the page too: its Events link filters the Events page to the Project.
    page.go_back()
    page.wait_for_url(url + "/projects")
    page.locator("article#demo p.links").get_by_role("link", name="Events", exact=True).click()
    page.wait_for_url(re.compile(r"/events\?.*project=demo"))
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(1)
    assert page.evaluate("window.__marker") == "same document", "a card's link reloaded the page"


def test_a_pause_written_to_a_project_shows_on_the_open_projects_page_without_a_reload(harness):
    root = harness.state_root("projects-pause")
    root.write_status(size=1, projects=[{"name": "demo"}, {"name": "another-project"}])
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/projects")
    card = page.locator("article#demo")
    expect(card).to_be_visible()
    assert "Paused" not in card.inner_text(), card.inner_text()
    other = page.locator("article#another-project")
    other_element = other.element_handle()
    page.evaluate("window.__marker = 'same document'")

    root.write_pause("demo", datetime.now(timezone.utc) + timedelta(hours=2))

    # The page asks once a second, so the pause shows within about two.
    expect(card.locator("ul.facts li", has_text="Paused until")).to_have_count(1, timeout=2_500)
    expect(card.locator("h2 [data-tone]")).to_have_text("Paused")
    assert "Paused" not in other.inner_text(), other.inner_text()
    assert other_element.evaluate("(e) => e.isConnected"), "the other Project's card was replaced"
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"

    root.remove_pause("demo")
    expect(card.locator("ul.facts li", has_text="Paused until")).to_have_count(0, timeout=2_500)


def test_the_projects_page_has_one_top_level_heading_and_named_sections_at_320_pixels(harness):
    root = harness.state_root("projects-outline")
    root.write_status(size=1, projects=[{"name": "demo"}, {"name": "another-project"}])
    url = harness.serve(root)
    page = harness.page(width=320)
    refused = watch_for_refusals(page)
    page.goto(url + "/projects")
    expect(page.locator("article.project")).to_have_count(2)

    snapshot = page.locator("body").aria_snapshot()
    lines = [line.strip() for line in snapshot.splitlines()]
    top_level = [line for line in lines if re.search(r"\bheading\b.*\[level=1\]", line)]
    assert len(top_level) == 1 and '"Projects"' in top_level[0], f"{top_level}\n{snapshot}"
    for landmark in ('region "Pool"', 'region "Projects"', "banner", "main", 'link "Projects"'):
        assert any(line.startswith(f"- {landmark}") for line in lines), f"no {landmark}\n{snapshot}"
    for name in ("demo", "another-project"):
        assert any(re.match(rf'- heading "{name}\b.*\[level=2\]', line) for line in lines), \
            f"no card heading for {name}\n{snapshot}"

    expect(page.get_by_role("heading", level=1)).to_have_count(1)
    expect(page.get_by_role("region", name="Pool", exact=True)).to_be_visible()
    expect(page.get_by_role("region", name="Projects", exact=True)).to_be_visible()
    width = page.evaluate("document.documentElement.scrollWidth")
    assert width <= 320, f"scrolls sideways: scrollWidth {width} > innerWidth 320"
    assert not refused, refused


def running_child(root, id="demo-1", number=1, **columns):
    root.insert_child(
        id=id, number=number, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", **columns,
    )


def child_started(root, id, number, at):
    line = json.dumps({
        "schema": 1, "at": at, "event": "child-started", "project": "demo", "child": number,
        "childId": id, "issue": "201", "slot": 0, "kind": "work", "childLog": "/nonexistent/child.log",
        "pin": "0123456789abcdef", "spindriftVersion": "1.4.2",
    })
    root.insert_event(
        id=f"started-{id}", at=at, kind="child-started", project="demo", slot=0,
        child_id=id, child=number, event=line,
    )


def test_following_a_child_link_from_the_events_page_is_in_place_and_its_open_log_follows_appended_lines(harness):
    root = harness.state_root("child-app-follow")
    log = root.write_log("demo-1.log", "first line\n")
    running_child(root, child_log=str(log))
    child_started(root, "demo-1", 1, "2026-01-02T03:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events")
    feed_has_come(page)
    page.evaluate("window.__marker = 'same document'")

    page.locator('section[data-part="events"] li.event a[href="/child/demo-1"]').click()
    page.wait_for_url(url + "/child/demo-1")
    expect(page.locator('section[data-part="child"]')).to_be_visible()
    # The Child log is never read as rows, so the open log is the raw `pre`.
    shown = page.locator('section[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("first line")
    assert page.evaluate("window.__marker") == "same document", "following the Child link reloaded the page"

    with log.open("a") as appended:
        appended.write("second line\nthird line\n")
    expect(shown).to_contain_text("third line", timeout=10_000)
    assert shown.inner_text().startswith("first line\nsecond line"), shown.inner_text()
    assert page.evaluate("window.__marker") == "same document", "the log following reloaded the page"


def test_a_childs_readable_pass_log_in_the_app_appends_a_row_as_the_log_grows(harness):
    root = harness.state_root("child-app-readable")
    def speech(text):
        return json.dumps({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}) + "\n"
    pass_log = root.write_log("demo-1-pass-1.log", speech("one"))
    running_child(root, pass_logs=json.dumps([str(pass_log)]))
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/child/demo-1?tab=1")

    rows = page.locator('section[data-part="open-child"] ol[data-readable] li[data-kind="speech"]')
    expect(rows).to_have_count(1)
    expect(rows).to_have_text(["one"])

    with pass_log.open("a") as appended:
        appended.write(speech("two"))
    expect(rows).to_have_count(2, timeout=10_000)
    expect(rows).to_have_text(["one", "two"])


def test_a_childs_page_has_one_top_level_heading_and_named_sections_at_320_pixels(harness):
    root = harness.state_root("child-outline")
    log = root.write_log("demo-1.log", "a line\n")
    running_child(root, child_log=str(log))
    url = harness.serve(root)
    page = harness.page(width=320)
    refused = watch_for_refusals(page)
    page.goto(url + "/child/demo-1")
    expect(page.locator('section[data-part="open-child"] pre[data-log]')).to_contain_text("a line")

    snapshot = page.locator("body").aria_snapshot()
    lines = [line.strip() for line in snapshot.splitlines()]
    top_level = [line for line in lines if re.search(r"\bheading\b.*\[level=1\]", line)]
    assert len(top_level) == 1 and "Child 1 of demo" in top_level[0], f"{top_level}\n{snapshot}"
    for landmark in ('region "Child"', 'region "Open Child"', "banner", "main"):
        assert any(line.startswith(f"- {landmark}") for line in lines), f"no {landmark}\n{snapshot}"

    expect(page.get_by_role("heading", level=1)).to_have_count(1)
    expect(page.get_by_role("region", name="Child", exact=True)).to_be_visible()
    expect(page.get_by_role("region", name="Open Child", exact=True)).to_be_visible()
    width = page.evaluate("document.documentElement.scrollWidth")
    assert width <= 320, f"scrolls sideways: scrollWidth {width} > innerWidth 320"
    assert not refused, refused


def test_a_child_the_dashboard_has_no_record_of_says_no_such_page_in_the_app(harness):
    root = harness.state_root("child-no-such")
    url = harness.serve(root)
    page = harness.page(width=800)
    response = page.goto(url + "/child/nobody-9")
    assert response.status == 404, response.status
    expect(page.locator("#app header")).to_be_visible()
    expect(page.locator("#app main h1")).to_have_text("Not found")
    expect(page.locator("#app main")).to_contain_text("No such page: /child/nobody-9")
    expect(page.locator('#app section[data-part="child"]')).to_have_count(0)
    expect(page.locator('#app section[data-part="open-child"]')).to_have_count(0)


def test_a_settings_blocks_copy_button_puts_its_snippet_on_the_clipboard_and_says_so_for_a_moment(harness):
    root = harness.state_root("projects-copy")
    root.write_status(size=3, projects=[{"name": "demo", "enabled": True, "cap": 2}])
    url = harness.serve(root)
    page = harness.page(width=800)
    page.context.grant_permissions(["clipboard-read", "clipboard-write"], origin=url)
    page.goto(url + "/projects")
    block = page.locator("article#demo .settings")
    expect(block).to_have_count(1)
    copy = block.get_by_role("button", name="Copy", exact=True)
    snippet = block.locator("pre").inner_text()
    assert "enabled = true;" in snippet, snippet
    expect(page.locator('section[aria-label="Pool"]').get_by_role("button", name="Copy")).to_have_count(1)

    copy.click()
    expect(block.get_by_role("button", name="Copied", exact=True)).to_have_count(1)
    assert page.evaluate("navigator.clipboard.readText()") == snippet
    # A refresh in the meantime does not take the word back early.
    page.wait_for_timeout(1_100)
    expect(block.get_by_role("button", name="Copied", exact=True)).to_have_count(1)
    expect(block.get_by_role("button", name="Copy", exact=True)).to_have_count(1, timeout=1_500)

    page.locator('section[aria-label="Pool"]').get_by_role("button", name="Copy").click()
    assert page.evaluate("navigator.clipboard.readText()") == "pool.size = 3;"


def box_built(root, id, at, project="demo"):
    line = json.dumps({
        "schema": 1, "event": "box-built", "at": at, "project": project,
        "result": "succeeded", "output": "", "seconds": 3,
    })
    root.insert_event(id=id, at=at, kind="box-built", project=project, event=line)


def test_an_event_recorded_while_the_events_page_is_open_shows_without_a_reload(harness):
    root = harness.state_root("events-live")
    box_built(root, "box-1", "2026-01-02T10:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events")
    feed_has_come(page)
    page.evaluate("window.__loaded = true")
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(1)

    box_built(root, "box-2", "2026-01-02T11:00:00Z")

    # The page asks once a second, so the row shows within about two.
    expect(rows).to_have_count(2, timeout=2_500)
    assert page.evaluate("window.__loaded === true"), "the page reloaded"


def test_an_open_event_row_and_a_focused_link_survive_a_live_update(harness):
    root = harness.state_root("events-live-keep")
    box_built(root, "box-1", "2026-01-02T10:00:00Z")
    box_built(root, "box-2", "2026-01-02T10:30:00Z", project="another-project")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(2)

    # Mark the very elements, so a redraw that rebuilt them would lose the marks.
    page.evaluate("window.__loaded = true")
    row = rows.filter(has=page.locator('time[datetime="2026-01-02T10:00:00Z"]'))
    row.evaluate("element => { element.__same = true; }")
    row.locator("details > summary").click()
    expect(row.locator("details")).to_have_attribute("open", "")
    link = page.locator('main nav[aria-label] a[href]').first
    href = link.get_attribute("href")
    link.focus()
    link.evaluate("element => { element.__same = true; }")

    box_built(root, "box-3", "2026-01-02T11:00:00Z")
    expect(rows).to_have_count(3, timeout=2_500)

    assert page.evaluate("window.__loaded === true"), "the page reloaded"
    assert row.evaluate("element => element.__same === true"), "the open row was rebuilt"
    expect(row.locator("details")).to_have_attribute("open", "")
    focused = page.evaluate(
        "[document.activeElement.localName, document.activeElement.getAttribute('href'),"
        " document.activeElement.__same === true]"
    )
    assert focused == ["a", href, True], focused


def hold_list_requests(page):
    """Holds each request for the Events list until released; returns the held routes, oldest first."""
    held = []
    page.route("**/api/v0/events*", lambda route: held.append(route))
    return held


def wait_for_held(page, held, count):
    for _ in range(100):
        if len(held) >= count:
            return
        page.wait_for_timeout(50)
    raise AssertionError(f"{len(held)} list requests held, wanted {count}")


def event_stamps(page):
    return page.evaluate(
        "[...document.querySelectorAll('section[data-part=\"events\"] li.event time')]"
        ".map((el) => el.getAttribute('datetime'))"
    )


def test_following_a_filter_and_an_older_link_moves_the_events_page_without_a_reload(harness):
    root = harness.state_root("events-moves")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    box_built(root, child_id(3), "2026-01-02T12:00:00Z")
    box_built(root, child_id(4), "2026-01-02T13:00:00Z", project="another-project")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?size=2")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(2)
    page.evaluate("window.__marker = 'same document'")
    assert event_stamps(page) == ["2026-01-02T13:00:00Z", "2026-01-02T12:00:00Z"]
    filters = page.locator('main nav[aria-label="Filter events"]')
    held = hold_list_requests(page)

    filters.get_by_role("link", name="demo", exact=True).click()
    wait_for_held(page, held, 1)
    # The page being left stays drawn, and its address stays, until the next is ready.
    page.wait_for_timeout(200)
    assert event_stamps(page) == ["2026-01-02T13:00:00Z", "2026-01-02T12:00:00Z"]
    assert page.url == url + "/events?size=2", page.url
    held.pop().continue_()
    page.unroute("**/api/v0/events*")

    expect(rows.first.locator("time")).to_have_attribute("datetime", "2026-01-02T12:00:00Z")
    assert event_stamps(page) == ["2026-01-02T12:00:00Z", "2026-01-02T11:00:00Z"]
    assert page.url == url + "/events?size=2&project=demo", page.url
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"
    expect(filters.get_by_role("link", name="demo", exact=True)).to_have_attribute("aria-current", "true")

    page.get_by_role("link", name="Older", exact=True).click()
    expect(rows.first.locator("time")).to_have_attribute("datetime", "2026-01-02T10:00:00Z")
    assert event_stamps(page) == ["2026-01-02T10:00:00Z"]
    assert page.url.startswith(url + "/events?size=2&project=demo&before="), page.url
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"
    expect(page.get_by_role("link", name="Older", exact=True)).to_have_count(0)


def list_requests(page):
    """Collects the addresses asked of the Events list, from now on."""
    asked = []
    page.on(
        "request",
        lambda request: asked.append(request.url) if "/api/v0/events" in request.url else None,
    )
    return asked


def test_back_and_forward_show_a_still_current_events_page_at_once(harness):
    root = harness.state_root("events-back-forward")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    box_built(root, child_id(3), "2026-01-02T12:00:00Z")
    box_built(root, child_id(4), "2026-01-02T13:00:00Z", project="another-project")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?size=2")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(2)
    page.evaluate("window.__marker = 'same document'")
    link = page.locator('main nav[aria-label="Filter events"]').get_by_role("link", name="demo", exact=True)
    link.click()
    expect(link).to_have_attribute("aria-current", "true")
    asked = list_requests(page)

    page.go_back()
    expect(rows.first.locator("time")).to_have_attribute("datetime", "2026-01-02T13:00:00Z", timeout=300)
    assert event_stamps(page) == ["2026-01-02T13:00:00Z", "2026-01-02T12:00:00Z"]
    assert page.url == url + "/events?size=2", page.url
    expect(link).not_to_have_attribute("aria-current", "true")

    page.go_forward()
    expect(rows.first.locator("time")).to_have_attribute("datetime", "2026-01-02T12:00:00Z", timeout=300)
    assert event_stamps(page) == ["2026-01-02T12:00:00Z", "2026-01-02T11:00:00Z"]
    assert page.url == url + "/events?size=2&project=demo", page.url
    expect(link).to_have_attribute("aria-current", "true")
    page.wait_for_timeout(300)
    assert asked == [], f"going back and forward asked again: {asked}"
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_back_to_an_events_page_whose_version_has_moved_waits_for_its_fresh_copy(harness):
    root = harness.state_root("events-back-moved")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    box_built(root, child_id(3), "2026-01-02T12:00:00Z")
    box_built(root, child_id(4), "2026-01-02T13:00:00Z", project="another-project")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?size=2")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(2)
    page.evaluate("window.__marker = 'same document'")
    link = page.locator('main nav[aria-label="Filter events"]').get_by_role("link", name="demo", exact=True)
    link.click()
    expect(link).to_have_attribute("aria-current", "true")
    box_built(root, child_id(5), "2026-01-02T14:00:00Z")
    # The page on show follows the new event, so the version it knows has moved past the first page's.
    expect(rows.first.locator("time")).to_have_attribute("datetime", "2026-01-02T14:00:00Z", timeout=2_500)
    held = hold_list_requests(page)

    page.go_back()
    wait_for_held(page, held, 1)
    page.wait_for_timeout(200)
    # The browser has moved the address; the page waits for the copy that is current.
    assert page.url == url + "/events?size=2", page.url
    assert event_stamps(page) == ["2026-01-02T14:00:00Z", "2026-01-02T12:00:00Z"]
    held.pop().continue_()
    page.unroute("**/api/v0/events*")

    expect(rows.first.locator("time")).to_have_attribute("datetime", "2026-01-02T14:00:00Z")
    assert event_stamps(page) == ["2026-01-02T14:00:00Z", "2026-01-02T13:00:00Z"]
    expect(link).not_to_have_attribute("aria-current", "true")
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_back_restores_the_scroll_position_the_events_page_was_left_at(harness):
    root = harness.state_root("events-back-scroll")
    for n in range(1, 15):
        box_built(root, child_id(n), f"2026-01-02T{10 + n // 60:02d}:{n % 60:02d}:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 300})
    page.goto(url + "/events?size=10")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(10)
    page.evaluate("window.__marker = 'same document'")
    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    left_at = page.evaluate("scrollY")
    assert left_at > 0, left_at

    page.get_by_role("link", name="Older", exact=True).click()
    expect(rows.first.locator("time")).to_have_attribute("datetime", "2026-01-02T10:04:00Z")
    assert page.evaluate("scrollY") == 0

    # A new event moves the version, so the first page is fetched afresh on Back; the page on show is
    # short in the meantime, and the browser would restore the scroll to it, clamped, before the fresh one is drawn.
    with page.expect_request("**/api/v0/events*"):
        box_built(root, child_id(99), "2026-01-02T12:00:00Z")
    page.wait_for_timeout(300)
    page.go_back()
    expect(rows.first.locator("time")).to_have_attribute("datetime", "2026-01-02T12:00:00Z")
    page.wait_for_timeout(200)
    assert page.evaluate("scrollY") == left_at, page.evaluate("scrollY")
    page.go_forward()
    expect(rows.first.locator("time")).to_have_attribute("datetime", "2026-01-02T10:04:00Z")
    page.wait_for_timeout(200)
    assert page.evaluate("scrollY") == 0, page.evaluate("scrollY")
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_going_back_and_at_once_forward_leaves_the_events_page_on_show_where_it_is(harness):
    root = harness.state_root("events-back-then-forward")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    box_built(root, child_id(3), "2026-01-02T12:00:00Z")
    box_built(root, child_id(4), "2026-01-02T13:00:00Z", project="another-project")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?size=2")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(2)
    page.evaluate("window.__marker = 'same document'")
    link = page.locator('main nav[aria-label="Filter events"]').get_by_role("link", name="demo", exact=True)
    link.click()
    expect(link).to_have_attribute("aria-current", "true")
    box_built(root, child_id(5), "2026-01-02T14:00:00Z")
    expect(rows.first.locator("time")).to_have_attribute("datetime", "2026-01-02T14:00:00Z", timeout=2_500)
    held = hold_list_requests(page)

    page.go_back()
    wait_for_held(page, held, 1)
    # Forward is to the page already on show, so it needs no copy of its own, and Back's is no longer wanted.
    page.go_forward()
    page.wait_for_timeout(200)
    held.pop().continue_()
    page.unroute("**/api/v0/events*")
    page.wait_for_timeout(500)

    assert held == [], f"the page on show was asked for again: {held}"
    assert event_stamps(page) == ["2026-01-02T14:00:00Z", "2026-01-02T12:00:00Z"]
    assert page.url == url + "/events?size=2&project=demo", page.url
    expect(link).to_have_attribute("aria-current", "true")
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_following_the_events_link_from_the_events_page_adds_no_history_entry(harness):
    root = harness.state_root("events-same-page-link")
    for n in range(1, 15):
        box_built(root, child_id(n), f"2026-01-02T{10 + n // 60:02d}:{n % 60:02d}:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 300})
    page.goto(url + "/events?size=10")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(10)
    page.evaluate("window.__marker = 'same document'")
    events_link = page.locator("header nav").get_by_role("link", name="Events", exact=True)

    # From another address the link moves the page in place, with an entry of its own.
    events_link.click()
    page.wait_for_url(url + "/events")
    expect(rows).to_have_count(14)
    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    left_at = page.evaluate("scrollY")
    assert left_at > 0, left_at
    entries = page.evaluate("history.length")

    # To the address already on show it is no move, as a browser treats a link to its own address.
    events_link.click()
    page.wait_for_timeout(500)
    assert page.evaluate("history.length") == entries, "a second entry was added for the same address"
    assert page.url == url + "/events", page.url
    assert page.evaluate("scrollY") == 0, page.evaluate("scrollY")

    # The entry on show is still the one its scroll is kept for.
    page.evaluate("scrollTo(0, 120)")
    page.wait_for_timeout(300)
    page.go_back()
    page.wait_for_url(url + "/events?size=10")
    expect(rows).to_have_count(10)
    page.go_forward()
    page.wait_for_url(url + "/events")
    expect(rows).to_have_count(14)
    page.wait_for_function("scrollY === 120")
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_a_reloaded_events_page_returns_to_where_it_was_scrolled(harness):
    root = harness.state_root("events-reload-scroll")
    for n in range(1, 15):
        box_built(root, child_id(n), f"2026-01-02T10:{n:02d}:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 300})
    page.goto(url + "/events?size=10")
    feed_has_come(page)
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(10)
    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    left_at = page.evaluate("scrollY")
    assert left_at > 0, left_at

    page.wait_for_timeout(400)
    page.reload()
    feed_has_come(page)
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(10)
    page.wait_for_timeout(200)
    assert page.evaluate("scrollY") == left_at, page.evaluate("scrollY")


def test_resting_the_pointer_on_an_events_link_fetches_its_page_before_the_click(harness):
    root = harness.state_root("events-prefetch-rest")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?size=2")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(2)
    page.evaluate("window.__marker = 'same document'")
    link = page.locator('main nav[aria-label="Filter events"]').get_by_role("link", name="demo", exact=True)
    asked = list_requests(page)

    link.hover()
    page.wait_for_timeout(500)
    assert len(asked) == 1 and asked[0].endswith("/api/v0/events?size=2&project=demo"), asked

    link.click()
    expect(link).to_have_attribute("aria-current", "true")
    page.wait_for_timeout(300)
    assert len(asked) == 1, f"the click asked again: {asked}"
    assert page.url == url + "/events?size=2&project=demo", page.url
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_a_look_entry_is_not_fetched_ahead_as_an_events_page(harness):
    root = harness.state_root("events-prefetch-look")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?size=2")
    feed_has_come(page)
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(1)
    asked = list_requests(page)

    menu = page.locator('details[data-part="look"]')
    menu.locator("summary").click()
    entries = menu.locator("a:not([aria-current])")
    expect(entries.first).to_be_visible()
    assert "/events?" in entries.first.get_attribute("href")
    entries.first.hover()
    page.wait_for_timeout(500)
    entries.nth(1).focus()
    page.mouse.down()
    page.mouse.up()
    page.wait_for_timeout(300)
    assert asked == [], asked


def test_focusing_an_events_link_fetches_its_page_before_it_is_followed(harness):
    root = harness.state_root("events-prefetch-focus")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?size=2")
    feed_has_come(page)
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(2)
    page.evaluate("window.__marker = 'same document'")
    link = page.locator('main nav[aria-label="Filter events"]').get_by_role("link", name="demo", exact=True)
    asked = list_requests(page)

    link.focus()
    page.wait_for_timeout(500)
    assert len(asked) == 1 and asked[0].endswith("/api/v0/events?size=2&project=demo"), asked

    page.keyboard.press("Enter")
    expect(link).to_have_attribute("aria-current", "true")
    page.wait_for_timeout(300)
    assert len(asked) == 1, f"following the link asked again: {asked}"
    assert page.url == url + "/events?size=2&project=demo", page.url
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_pressing_an_events_link_fetches_its_page_before_the_click_is_finished(harness):
    root = harness.state_root("events-prefetch-press")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?size=2")
    feed_has_come(page)
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(2)
    page.evaluate("window.__marker = 'same document'")
    link = page.locator('main nav[aria-label="Filter events"]').get_by_role("link", name="demo", exact=True)
    asked = list_requests(page)

    # Neither a rest nor a focus: the press alone, as a touch or a quick click would be.
    link.evaluate("(el) => el.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 }))")
    page.wait_for_timeout(300)
    assert len(asked) == 1 and asked[0].endswith("/api/v0/events?size=2&project=demo"), asked

    link.click()
    expect(link).to_have_attribute("aria-current", "true")
    page.wait_for_timeout(300)
    assert len(asked) == 1, f"the click asked again: {asked}"
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_focus_lands_on_the_events_heading_after_a_page_change_and_after_back(harness):
    root = harness.state_root("events-focus-heading")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    box_built(root, child_id(3), "2026-01-02T12:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?size=2")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(2)
    link = page.locator('main nav[aria-label="Filter events"]').get_by_role("link", name="demo", exact=True)
    focused = "[document.activeElement.localName, document.activeElement.textContent]"

    link.click()
    expect(link).to_have_attribute("aria-current", "true")
    assert page.evaluate(focused) == ["h1", "Events"], page.evaluate(focused)

    page.go_back()
    expect(link).not_to_have_attribute("aria-current", "true")
    assert page.evaluate(focused) == ["h1", "Events"], page.evaluate(focused)


def progress_bar_is_shown(page):
    return page.evaluate(
        "(() => { const bar = document.querySelector('.progress');"
        " return bar !== null && bar.getBoundingClientRect().height > 0; })()"
    )


def test_a_progress_bar_shows_only_once_an_events_page_has_been_waited_for_past_300_ms(harness):
    root = harness.state_root("events-progress")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    box_built(root, child_id(3), "2026-01-02T12:00:00Z")
    box_built(root, child_id(4), "2026-01-02T13:00:00Z", project="another-project")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?size=2")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(2)
    filters = page.locator('main nav[aria-label="Filter events"]')
    demo = filters.get_by_role("link", name="demo", exact=True)
    held = hold_list_requests(page)

    demo.click()
    wait_for_held(page, held, 1)
    page.wait_for_timeout(100)
    assert not progress_bar_is_shown(page), "the bar showed before the wait was long"
    page.wait_for_timeout(350)
    assert progress_bar_is_shown(page), "no bar after a wait past 300 ms"
    held.pop().continue_()
    page.unroute("**/api/v0/events*")
    expect(demo).to_have_attribute("aria-current", "true")
    assert not progress_bar_is_shown(page), "the bar stayed after the page arrived"

    # A page fetched ahead of the click is there at once, so nothing is waited for.
    page.evaluate(
        "window.__bars = 0; new MutationObserver(() => {"
        " if (document.querySelector('.progress')) window.__bars++; })"
        ".observe(document.body, { childList: true, subtree: true })"
    )
    other = filters.get_by_role("link", name="another-project", exact=True)
    other.focus()
    page.wait_for_timeout(500)
    other.click()
    expect(other).to_have_attribute("aria-current", "true")
    page.wait_for_timeout(450)
    assert page.evaluate("window.__bars") == 0, "the bar showed for a page that was already there"


def test_the_progress_bar_animates_only_where_motion_is_not_reduced(harness):
    root = harness.state_root("events-progress-motion")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    url = harness.serve(root)

    def running_while_waiting(reduced_motion):
        page = harness.page(width=800, reduced_motion=reduced_motion)
        page.goto(url + "/events?size=1")
        feed_has_come(page)
        held = hold_list_requests(page)
        page.get_by_role("link", name="Older", exact=True).click()
        wait_for_held(page, held, 1)
        page.wait_for_timeout(450)
        assert progress_bar_is_shown(page), "no bar after a wait past 300 ms"
        return page.evaluate(
            "(() => { const bar = document.querySelector('.progress'); const style = getComputedStyle(bar);"
            " return [bar.getAnimations().length, style.animationName, style.transitionDuration]; })()"
        )

    assert running_while_waiting(reduced_motion=False)[0] > 0, "the bar does not move where motion is welcome"
    assert running_while_waiting(reduced_motion=True) == [0, "none", "0s"]


def tab_until(page, matches):
    """Presses Tab until the focused element satisfies the JavaScript predicate `matches`."""
    for _ in range(40):
        page.keyboard.press("Tab")
        if page.evaluate(f"({matches})(document.activeElement)"):
            return
    raise AssertionError("not reached by Tab")


def test_the_events_page_is_used_by_keyboard_alone_and_focus_carries_on_from_its_heading(harness):
    root = harness.state_root("events-keyboard")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    box_built(root, child_id(3), "2026-01-02T12:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/events?size=2")
    feed_has_come(page)
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(2)
    page.evaluate("window.__marker = 'same document'")
    named = lambda text: f"(el) => el.localName === 'a' && el.textContent === '{text}'"

    # The Look menu is a disclosure in the header, before the page's own links.
    tab_until(page, "(el) => el.localName === 'summary'")
    page.keyboard.press("Enter")
    assert page.evaluate("document.activeElement.parentElement.open"), "the menu did not open by keyboard"
    page.keyboard.press("Enter")

    tab_until(page, named("demo"))
    page.keyboard.press("Enter")
    expect(page.locator('main nav[aria-label="Filter events"] a[aria-current="true"]')).to_have_text("demo")
    assert page.evaluate("document.activeElement.localName") == "h1"
    # From the heading, Tab goes on into the page.
    page.keyboard.press("Tab")
    assert page.evaluate("document.activeElement.closest('nav')?.getAttribute('aria-label')") == "Filter events"

    tab_until(page, named("Older"))
    page.keyboard.press("Enter")
    expect(page.get_by_role("link", name="Older", exact=True)).to_have_count(0)
    assert page.evaluate("document.activeElement.localName") == "h1"
    assert page.url.startswith(url + "/events?size=2&project=demo&before="), page.url
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_a_modified_or_middle_click_on_an_events_link_is_left_to_the_browser_and_the_ledger_loads_whole(harness):
    root = harness.state_root("events-left-to-the-browser")
    box_built(root, "box-1", "2026-01-02T10:00:00Z")
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/events")
    feed_has_come(page)
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(1)
    page.evaluate("window.__marker = 'same document'")
    link = page.locator('main nav[aria-label="Filter events"]').get_by_role("link", name="demo", exact=True)

    for click in ({"modifiers": ["Control"]}, {"modifiers": ["Shift"]}, {"button": "middle"}):
        with page.context.expect_page() as opened:
            link.click(**click)
        other = opened.value
        other.wait_for_load_state()
        assert other.url == url + "/events?project=demo", (click, other.url)
        other.close()
        assert page.url == url + "/events", (click, page.url)
        assert page.evaluate("window.__marker") == "same document", (click, "the page reloaded")

    # The Ledger is not the app's to move to yet: the link loads it whole.
    page.locator("header nav").get_by_role("link", name="Katabatic", exact=True).click()
    page.wait_for_url(url + "/")
    assert page.evaluate("window.__marker") is None, "the page was not loaded again"


def test_a_fragment_move_on_the_no_such_page_does_not_load_the_page_again(harness):
    root = harness.state_root("no-such-page-fragment")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/nope")
    expect(page.locator("#app main")).to_contain_text("No such page: /nope")
    page.evaluate("window.__marker = 'same document'")

    page.evaluate("location.hash = 'x'")
    page.wait_for_url(url + "/nope#x")
    page.evaluate("history.back()")
    page.wait_for_url(url + "/nope")
    page.wait_for_timeout(500)
    assert page.evaluate("window.__marker") == "same document", "the page was loaded again"


def test_an_address_the_dashboard_has_no_page_for_says_so_in_the_app_and_asks_for_no_events(harness):
    root = harness.state_root("no-such-page")
    box_built(root, "box-1", "2026-01-02T10:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    asked = []
    page.on(
        "request",
        lambda request: asked.append(request.url) if "/api/v0/events" in request.url else None,
    )
    response = page.goto(url + "/no/such/page")
    assert response.status == 404, response.status
    expect(page.locator("#app header")).to_be_visible()
    expect(page.locator("#app main h1")).to_have_text("Not found")
    expect(page.locator("#app main")).to_contain_text("No such page: /no/such/page")
    expect(page.locator("#app section[data-part='events']")).to_have_count(0)
    page.wait_for_timeout(2_500)
    assert asked == [], asked
    # The header's Events link is an ordinary load from here.
    page.evaluate("window.__marker = 'same document'")
    page.get_by_role("link", name="Events", exact=True).click()
    page.wait_for_url(url + "/events")
    assert page.evaluate("window.__marker") is None, "the page was not loaded again"
    feed_has_come(page)
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(1)


def test_the_look_links_on_an_address_with_no_page_stay_on_this_host(harness):
    root = harness.state_root("no-such-page-self-links")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "//evil.example?look=nord")
    links = page.locator("#app header details[data-part='look'] a")
    expect(links.first).to_be_attached()
    hrefs = links.evaluate_all("els => els.map(el => el.getAttribute('href'))")
    assert hrefs and all(href.startswith("/evil.example") for href in hrefs), hrefs
    # Choosing a look rewrites the address in place, on this host.
    page.locator("#app header details[data-part='look']").evaluate("el => el.open = true")
    page.get_by_role("link", name="Dracula", exact=True).click()
    page.wait_for_function("location.search === ''")
    assert page.url == url + "//evil.example", page.url


def test_a_hidden_events_page_makes_no_requests_and_asks_at_once_when_shown(harness):
    root = harness.state_root("events-hidden")
    box_built(root, "box-1", "2026-01-02T10:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    # Reads as visible until the test flips the flag, from before the page's own scripts run.
    page.add_init_script(
        """
        window.__hidden = false;
        Object.defineProperty(document, 'visibilityState', {
            get: () => (window.__hidden ? 'hidden' : 'visible'),
        });
        """
    )
    asked = []
    page.on(
        "request",
        lambda request: asked.append(request.url) if "/api/v0/" in request.url else None,
    )
    page.goto(url + "/events")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(1)

    page.evaluate(
        "window.__hidden = true; document.dispatchEvent(new Event('visibilitychange'))"
    )
    # An answer already on its way when the page was hidden may still be counted; let it land.
    page.wait_for_timeout(500)
    box_built(root, "box-2", "2026-01-02T11:00:00Z")
    asked.clear()
    page.wait_for_timeout(3_000)
    assert asked == [], f"a hidden page asked: {asked}"
    assert rows.count() == 1

    with page.expect_request(lambda request: "/api/v0/" in request.url, timeout=500):
        page.evaluate(
            "window.__hidden = false; document.dispatchEvent(new Event('visibilitychange'))"
        )
    expect(rows).to_have_count(2, timeout=1_000)


def test_stopping_the_server_marks_the_events_page_not_current_and_keeps_its_figures(harness):
    root = harness.state_root("events-stopped")
    box_built(root, "box-1", "2026-01-02T10:00:00Z")
    box_built(root, "box-2", "2026-01-02T11:00:00Z")
    url = harness.serve(root)
    server = harness.processes[-1]
    page = harness.page(width=800)
    page.goto(url + "/events")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(2)
    status = page.locator('header p[role="status"]')
    mark = status.locator('[data-part="not-current"]')
    expect(status).to_have_count(1)
    expect(status).to_be_empty()
    expect(mark).to_have_count(0)
    expect(page.locator('main[data-current="false"]')).to_have_count(0)
    before = rows.all_inner_texts()

    server.terminate()
    server.wait()

    expect(mark).to_have_text(
        "Not current: the Dashboard cannot be reached, so this is what was last known.",
        timeout=5_000,
    )
    expect(page.locator('main[data-current="false"]')).to_have_count(1)
    assert rows.all_inner_texts() == before, "the last figures changed"


def test_polling_the_live_view_with_nothing_changed_is_answered_as_not_modified(harness):
    root = harness.state_root("events-not-modified")
    box_built(root, "box-1", "2026-01-02T10:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    answers = []
    page.on(
        "response",
        lambda response: answers.append(response.status)
        if response.url.split("?")[0].endswith("/api/v0/live")
        else None,
    )
    page.goto(url + "/events")
    feed_has_come(page)
    # The first answer to the Live view may be a whole body, which names the version to ask against.
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(1)
    page.wait_for_timeout(1_500)
    answers.clear()

    page.wait_for_timeout(4_000)

    assert len(answers) >= 3, f"{len(answers)} polls in 4 seconds"
    assert set(answers) == {304}, answers


# The build a swapped answer names, in place of the one the program was built as.
SWAPPED_BUILD = "a-build-that-took-over"


class BuildSwap:
    """Stands in for a newer build taking over the server: once `now()` is called, the API names
    another build in X-Katabatic-Build, and a document load carries the same build in its
    `data-build`, so a page that reloads agrees with the API and does not reload again. The
    program itself is never restarted. `garble(path, body)` instead answers one API path with a
    body the app cannot decode, under the build the answer really names."""

    def __init__(self, page):
        self.swapped = False
        self.garbled = {}
        self.held = []
        self.hold_events = False
        self.documents = []
        page.on(
            "request",
            lambda request: self.documents.append(request.url)
            if request.resource_type == "document"
            else None,
        )
        page.route("**/api/v0/*", self._api)
        page.route(lambda url: url.endswith("/events"), self._document)

    def now(self):
        self.swapped = True

    def garble(self, path, body):
        self.garbled[path] = body

    def ungarble(self, path):
        self.garbled.pop(path, None)

    def _api(self, route):
        path = route.request.url.split("?")[0]
        if self.hold_events and path.endswith("/api/v0/events"):
            self.held.append(route)
            return
        response = route.fetch()
        headers = dict(response.headers)
        if self.swapped:
            headers["x-katabatic-build"] = SWAPPED_BUILD
        for suffix, body in self.garbled.items():
            if path.endswith(suffix):
                headers.pop("content-length", None)
                headers["content-type"] = "application/json"
                headers.pop("etag", None)
                route.fulfill(status=200, headers=headers, body=body)
                return
        route.fulfill(response=response, headers=headers)

    def _document(self, route):
        if route.request.resource_type != "document":
            route.fallback()
            return
        response = route.fetch()
        if not self.swapped:
            route.fulfill(response=response)
            return
        text = re.sub(r'data-build="[^"]*"', f'data-build="{SWAPPED_BUILD}"', response.text())
        headers = {k: v for k, v in response.headers.items() if k.lower() != "content-length"}
        route.fulfill(response=response, headers=headers, body=text)

    def reloads(self):
        return len(self.documents) - 1


def updated_mark(page):
    return page.locator('header p[role="status"] [data-part="updated"]')


def a_page_with_a_swapped_build(harness, name, *, hidden_flag=False):
    """An open Events page with one event, and the swap that takes the build over; returns
    (page, swap, root, url). `hidden_flag` lets the test flip the page's visibility."""
    root = harness.state_root(name)
    box_built(root, "box-1", "2026-01-02T10:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    if hidden_flag:
        page.add_init_script(
            """
            window.__hidden = false;
            Object.defineProperty(document, 'visibilityState', {
                get: () => (window.__hidden ? 'hidden' : 'visible'),
            });
            """
        )
    swap = BuildSwap(page)
    page.goto(url + "/events")
    feed_has_come(page)
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(1)
    expect(updated_mark(page)).to_have_count(0)
    return page, swap, root, url


def test_a_new_build_on_the_api_shows_the_updated_mark_and_freezes_the_figures(harness):
    page, swap, root, _ = a_page_with_a_swapped_build(harness, "build-swapped")
    rows = page.locator('section[data-part="events"] li.event')
    status = page.locator('header p[role="status"]')

    swap.now()

    expect(updated_mark(page)).to_have_count(1, timeout=3_000)
    expect(status.locator('[data-part="not-current"]')).to_have_count(0)
    assert updated_mark(page).inner_text().strip() != "", "the updated mark says nothing"
    box_built(root, "box-2", "2026-01-02T11:00:00Z")
    page.wait_for_timeout(2_500)
    assert rows.count() == 1, "the figures changed after the build was swapped"


def test_an_api_answer_the_app_cannot_decode_shows_the_updated_mark_not_broken_data(harness):
    for case, body in (("not-json", "<html>a proxy's page</html>"), ("wrong-shape", '{"nope": 1}')):
        page, swap, _, _ = a_page_with_a_swapped_build(harness, f"undecodable-{case}")
        rows = page.locator('section[data-part="events"] li.event')

        swap.garble("/api/v0/live", body)

        expect(updated_mark(page)).to_have_count(1, timeout=3_000)
        expect(page.locator('header p[role="status"] [data-part="not-current"]')).to_have_count(0)
        expect(rows).to_have_count(1)
        expect(page.locator("main")).not_to_contain_text("undefined")


def test_the_updated_page_reloads_when_its_tab_becomes_hidden(harness):
    page, swap, _, _ = a_page_with_a_swapped_build(harness, "build-swapped-hidden", hidden_flag=True)
    swap.now()
    expect(updated_mark(page)).to_have_count(1, timeout=3_000)
    assert swap.reloads() == 0

    page.evaluate(
        "window.__hidden = true; document.dispatchEvent(new Event('visibilitychange'))"
    )

    # Well inside the idle wait, so it is the hiding that reloaded the page.
    page.wait_for_timeout(1_500)
    assert swap.reloads() == 1, f"{swap.reloads()} reloads"


def test_a_page_reloaded_once_for_an_unreadable_answer_still_reloads_for_a_new_build(harness):
    page, swap, _, _ = a_page_with_a_swapped_build(harness, "build-swapped-after-garble", hidden_flag=True)
    hide = "window.__hidden = true; document.dispatchEvent(new Event('visibilitychange'))"
    swap.garble("/api/v0/live", "<html>a proxy's page</html>")
    expect(updated_mark(page)).to_have_count(1, timeout=3_000)
    # The updated page asks no more, so the proxy can be put right before the reload.
    swap.ungarble("/api/v0/live")
    page.evaluate(hide)
    page.wait_for_timeout(1_500)
    assert swap.reloads() == 1, f"{swap.reloads()} reloads"

    # The reloaded page is answered by its own build, which is what clears the memory of the reload.
    feed_has_come(page)
    page.wait_for_timeout(2_500)
    expect(updated_mark(page)).to_have_count(0)
    swap.now()
    expect(updated_mark(page)).to_have_count(1, timeout=3_000)
    page.evaluate(hide)

    page.wait_for_timeout(1_500)
    assert swap.reloads() == 2, f"{swap.reloads()} reloads"


def test_a_page_still_unreadable_after_its_reload_does_not_reload_again(harness):
    page, swap, _, _ = a_page_with_a_swapped_build(harness, "garbled-after-reload", hidden_flag=True)
    hide = "window.__hidden = true; document.dispatchEvent(new Event('visibilitychange'))"
    swap.garble("/api/v0/live", "<html>a proxy's page</html>")
    expect(updated_mark(page)).to_have_count(1, timeout=3_000)
    page.evaluate(hide)
    page.wait_for_timeout(1_500)
    assert swap.reloads() == 1, f"{swap.reloads()} reloads"

    # The same answer again, on the build it reloaded from: neither a few idle seconds nor hiding may reload it again.
    expect(updated_mark(page)).to_have_count(1, timeout=5_000)
    page.wait_for_timeout(6_000)
    page.evaluate(hide)
    page.wait_for_timeout(1_500)
    assert swap.reloads() == 1, f"{swap.reloads()} reloads"


def test_an_updated_page_that_cannot_store_its_reload_stays_rather_than_loop(harness):
    page, swap, _, _ = a_page_with_a_swapped_build(harness, "garbled-no-storage", hidden_flag=True)
    page.evaluate(
        "void (Storage.prototype.setItem = () => { throw new DOMException('full', 'QuotaExceededError') })"
    )
    swap.garble("/api/v0/live", "<html>a proxy's page</html>")
    expect(updated_mark(page)).to_have_count(1, timeout=3_000)

    page.evaluate("window.__hidden = true; document.dispatchEvent(new Event('visibilitychange'))")
    page.wait_for_timeout(7_000)

    # Without the entry the loop guard could not hold, so neither hiding nor the idle wait may reload.
    assert swap.reloads() == 0, f"{swap.reloads()} reloads"
    expect(updated_mark(page)).to_have_count(1)


def test_the_updated_page_reloads_at_the_next_in_app_click(harness):
    page, swap, _, _ = a_page_with_a_swapped_build(harness, "build-swapped-click")
    swap.now()
    expect(updated_mark(page)).to_have_count(1, timeout=3_000)
    menu = page.locator('details[data-part="look"]')
    menu.locator("summary").click()

    menu.get_by_role("link", name="Gruvbox").click()

    page.wait_for_timeout(1_000)
    assert swap.reloads() == 1, f"{swap.reloads()} reloads"


def test_the_updated_page_reloads_after_a_few_idle_seconds(harness):
    page, swap, _, _ = a_page_with_a_swapped_build(harness, "build-swapped-idle")
    swap.now()
    expect(updated_mark(page)).to_have_count(1, timeout=3_000)

    page.wait_for_timeout(2_000)
    assert swap.reloads() == 0, "the page reloaded before it had been idle a few seconds"

    # Five idle seconds from the mark, with some slack.
    page.wait_for_timeout(5_000)
    assert swap.reloads() == 1, f"{swap.reloads()} reloads"


def test_the_updated_page_never_reloads_while_the_look_menu_is_open(harness):
    page, swap, _, _ = a_page_with_a_swapped_build(harness, "build-swapped-menu")
    menu = page.locator('details[data-part="look"]')
    menu.locator("summary").click()
    expect(menu).to_have_attribute("open", "")
    swap.now()
    expect(updated_mark(page)).to_have_count(1, timeout=3_000)

    page.wait_for_timeout(7_000)
    assert swap.reloads() == 0, "the page reloaded with the Look menu open"

    # Shut without a click, so it is the idle wait that reloads.
    menu.evaluate("(details) => { details.open = false; }")
    page.wait_for_timeout(7_000)
    assert swap.reloads() == 1, f"{swap.reloads()} reloads"


def test_the_updated_page_never_reloads_while_text_is_being_typed(harness):
    page, swap, _, _ = a_page_with_a_swapped_build(harness, "build-swapped-typing")
    # The Events page has no text field of its own.
    page.evaluate(
        """() => {
            const field = document.createElement("input");
            field.type = "text";
            document.body.append(field);
            field.focus();
        }"""
    )
    page.keyboard.type("a")
    swap.now()
    expect(updated_mark(page)).to_have_count(1, timeout=3_000)

    page.wait_for_timeout(7_000)
    assert swap.reloads() == 0, "the page reloaded while text was being typed"

    # Left without a keystroke, so it is the idle wait that reloads.
    page.evaluate("() => document.activeElement.blur()")
    page.wait_for_timeout(7_000)
    assert swap.reloads() == 1, f"{swap.reloads()} reloads"


def test_a_reloaded_events_page_is_drawn_at_once_with_the_list_in_the_html(harness):
    root = harness.state_root("events-at-once")
    box_built(root, "box-1", "2026-01-02T10:00:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.add_init_script(
        """
        window.__sawLoading = false;
        const look = () => {
            if (document.body && document.body.innerText.includes('Loading events.')) {
                window.__sawLoading = true;
            }
        };
        new MutationObserver(look).observe(document, {
            childList: true, subtree: true, characterData: true,
        });
        document.addEventListener('DOMContentLoaded', look);
        """
    )
    swap = BuildSwap(page)
    page.goto(url + "/events")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(1)

    # Asked for the list again, the API never answers.
    swap.hold_events = True
    page.reload()

    expect(rows).to_have_count(1, timeout=1_500)
    assert not page.evaluate("window.__sawLoading"), "Loading events. showed after the reload"
    assert page.get_by_text("Loading events.").count() == 0


# WCAG 1.4.12 text spacing, the most a reader may impose without losing content.
TEXT_SPACING = """* { line-height: 1.5 !important; letter-spacing: 0.12em !important;
  word-spacing: 0.16em !important; } p { margin-bottom: 2em !important; }"""


def add_text_spacing(page):
    """Imposes TEXT_SPACING. A constructed stylesheet, as the app's page refuses an inline style."""
    page.evaluate(
        "css => { const sheet = new CSSStyleSheet(); sheet.replaceSync(css);"
        " document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet]; }",
        TEXT_SPACING,
    )

# A cell cuts text off when it clips (overflow other than visible) content wider or taller than its
# box; scrollWidth and scrollHeight count the clipped part. An ellipsis only appears on such a cell.
# The visually-hidden wording clips on purpose, so it is not a cell.
CLIPPED_CELLS = """section => [...section.querySelectorAll('li > div *:not(.visually-hidden)')].filter(cell => {
  const style = getComputedStyle(cell);
  const clips = [style.overflowX, style.overflowY].some(value => value !== 'visible');
  return clips && (cell.scrollWidth > cell.clientWidth || cell.scrollHeight > cell.clientHeight);
}).map(cell => cell.tagName.toLowerCase() + ' ' + cell.textContent.trim())"""


def test_history_and_events_cells_wrap_instead_of_cutting_text_off(harness):
    root = harness.state_root("wrapping")
    seed_history_and_events(root, "a-project-with-a-name-long-enough-to-overflow-any-column-" * 2)
    url = harness.serve(root)
    for width in (320, 1280):
        page = harness.page(width=width)
        for path, section in (("/", "history"), ("/events", "events")):
            page.goto(url + path)
            feed_has_come(page)
            add_text_spacing(page)
            cut_off = page.locator(f'section[data-part="{section}"]').evaluate(CLIPPED_CELLS)
            assert not cut_off, f"{path} at {width}px cuts off: {cut_off}"
            if width == 1280:
                first_row = page.locator(f'section[data-part="{section}"] li').first
                lefts = first_row.evaluate(CELL_LEFTS)
                assert len(set(lefts)) > 1, f"{path} at {width}px lost its columns: lefts {lefts}"


# The header's controls: nav links, status age, UTC note, the theme control and the Look menu's
# summary. Entries inside the menu's list are checked separately, once it is open.
HEADER_CONTROLS = """() => [...document.querySelectorAll(
    'header a, header p, header summary, header [role=img]')]
  // The status line stays mounted so its notice is announced; while empty it is no control.
  .filter(el => !el.closest('details ul') && !el.matches('p[role=status]:empty'))
  .map(el => {
    const box = el.getBoundingClientRect();
    return {name: el.tagName.toLowerCase() + ' ' + el.textContent.trim().slice(0, 20),
            left: box.left, right: box.right, width: box.width, height: box.height,
            focusable: el.matches('a, summary')};
  })"""

FOCUSED_HEADER_CONTROL = """() => {
  const el = document.activeElement;
  if (!el.closest('header') || el.closest('details ul')) return null;
  const box = el.getBoundingClientRect();
  return el.tagName.toLowerCase() + ' ' + el.textContent.trim().slice(0, 20)
    + (box.left < 0 || box.right > innerWidth ? ' OFFSCREEN' : '');
}"""


# A cap on Tabs, so a focus trap fails the test rather than looping forever.
MAX_TABS = 60


def test_every_header_control_is_reachable_at_320_pixels(harness):
    with_status = harness.state_root("header")
    without_status = harness.state_root("header-without-status")
    (without_status.path / "status.json").unlink()
    # Without the status file there is no status age, so one control fewer.
    for root, least_controls in ((with_status, 6), (without_status, 5)):
        url = harness.serve(root)
        for spacing in (False, True):
            page = harness.page(width=320)
            for path in ("/", "/events", "/projects"):
                where = f"{path}{' with text spacing' if spacing else ''}"
                if root is without_status:
                    where += " without a status file"
                page.goto(url + path)
                feed_has_come(page)
                if spacing:
                    add_text_spacing(page)
                controls = page.evaluate(HEADER_CONTROLS)
                assert len(controls) >= least_controls, f"{where}: {controls}"
                outside = [c["name"] for c in controls
                           if c["width"] == 0 or c["height"] == 0 or c["left"] < 0
                           or c["right"] > 320]
                assert not outside, f"{where}: outside 0..320 or empty: {outside}"
                scroll = page.evaluate("document.documentElement.scrollWidth")
                assert scroll <= 320, f"{where} scrolls sideways: scrollWidth {scroll} > 320"
                header = page.evaluate(
                    "[document.querySelector('header').scrollWidth,"
                    " document.querySelector('header').clientWidth]")
                assert header[0] <= header[1], \
                    f"{where}: header scrollWidth {header[0]} > {header[1]}"
                reached = []
                for _ in range(MAX_TABS):
                    page.keyboard.press("Tab")
                    name = page.evaluate(FOCUSED_HEADER_CONTROL)
                    if name:
                        reached.append(name)
                    elif reached:
                        break
                else:
                    raise AssertionError(
                        f"{where}: {MAX_TABS} Tabs never left the header; reached {reached}")
                missing = [c["name"] for c in controls
                           if c["focusable"] and c["name"] not in reached]
                assert not missing, f"{where}: Tab never reaches {missing}; reached {reached}"
                offscreen = [name for name in reached if name.endswith("OFFSCREEN")]
                assert not offscreen, f"{where}: focused off screen: {offscreen}"
                page.locator("header summary").click()
                items = page.locator("header details ul a")
                for index in range(items.count()):
                    box = items.nth(index).bounding_box()
                    assert box and box["x"] >= 0 and box["x"] + box["width"] <= 320, \
                        f"{where}: Look menu entry {index} at {box}"


def test_unchanged_cards_and_rows_survive_a_refresh_that_changes_their_siblings(harness):
    root = harness.state_root("keyed")
    started = "2026-01-02T0{}:00:00Z"
    for number in (1, 2):
        root.insert_child(
            id=f"demo-{number}", number=number, project="demo", kind="issue", slot=number - 1,
            state="running", started_at=started.format(number),
        )
    root.insert_child(
        id="demo-3", number=3, project="demo", kind="issue", slot=2, state="ended",
        started_at=started.format(3), ended_at="2026-01-02T08:00:00Z", outcome="complete",
    )
    both = [
        {"slot": n, "project": "demo", "child": n + 1, "started": started.format(n + 1)}
        for n in (0, 1)
    ]
    root.write_status(size=3, busy={0: ("demo", 1), 1: ("demo", 2)}, children=both)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    card = 'section[data-part="running"] [data-key="demo-1"]'
    row = 'section[data-part="history"] [data-key="demo-3"]'
    expect(page.locator(card)).to_have_count(1)
    expect(page.locator(row)).to_have_count(1)
    # Marks that only these very elements carry, and a selection inside the History row.
    selected = page.evaluate(
        """([card, row]) => {
            document.querySelector(card).mark = 'card';
            const el = document.querySelector(row);
            el.mark = 'row';
            const text = document.createTreeWalker(el, NodeFilter.SHOW_TEXT, {
                acceptNode: (n) => (n.data.trim() ? 1 : 3),
            }).nextNode();
            getSelection().setBaseAndExtent(text, 0, text, text.data.trim().length);
            return getSelection().toString();
        }""",
        [card, row],
    )
    assert selected.strip(), "nothing was selected"

    # demo-2 ends and a new row appears, so Running and History both change around the others.
    root.end_child("demo-2", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.insert_child(
        id="demo-4", number=4, project="demo", kind="issue", slot=2, state="ended",
        started_at=started.format(4), ended_at="2026-01-02T04:30:00Z", outcome="complete",
    )
    root.write_status(size=3, busy={0: ("demo", 1)}, children=both[:1])
    expect(page.locator('section[data-part="running"] [data-key="demo-2"]')).to_have_count(
        0, timeout=10_000
    )
    expect(page.locator('section[data-part="history"] [data-key="demo-4"]')).to_have_count(1)

    kept = page.evaluate(
        """([card, row]) => [
            document.querySelector(card).mark, document.querySelector(row).mark,
            getSelection().toString(),
        ]""",
        [card, row],
    )
    assert kept == ["card", "row", selected], kept


def test_a_child_starting_inserts_one_running_card_and_one_finishing_removes_one(harness):
    root = harness.state_root("running-keyed")
    started = "2026-01-02T0{}:00:00Z"
    entries = {
        n: {"slot": n - 1, "project": "demo", "child": n, "started": started.format(n)}
        for n in (1, 2, 3)
    }
    for number in (1, 3):
        root.insert_child(
            id=f"demo-{number}", number=number, project="demo", kind="issue", slot=number - 1,
            state="running", started_at=started.format(number),
        )
    root.write_status(
        size=3, busy={0: ("demo", 1), 2: ("demo", 3)}, children=[entries[1], entries[3]]
    )
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    cards = page.locator('section[data-part="running"] li[data-key]')
    keys = "els => els.map((el) => el.dataset.key)"
    marks = "els => els.map((el) => el.mark)"
    expect(cards).to_have_count(2)
    page.evaluate(
        """() => document.querySelectorAll('section[data-part="running"] li[data-key]')
            .forEach((el) => { el.mark = el.dataset.key; })"""
    )

    # demo-2 started between the others in time order, so its card lands between them.
    root.insert_child(
        id="demo-2", number=2, project="demo", kind="issue", slot=1, state="running",
        started_at=started.format(2),
    )
    root.write_status(
        size=3, busy={0: ("demo", 1), 1: ("demo", 2), 2: ("demo", 3)},
        children=[entries[1], entries[2], entries[3]],
    )
    expect(cards).to_have_count(3, timeout=10_000)
    assert cards.evaluate_all(keys) == ["demo-1", "demo-2", "demo-3"]
    assert cards.evaluate_all(marks) == ["demo-1", None, "demo-3"]

    # demo-1 finishes; the two cards left are the same elements.
    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.write_status(
        size=3, busy={1: ("demo", 2), 2: ("demo", 3)}, children=[entries[2], entries[3]]
    )
    expect(cards).to_have_count(2, timeout=10_000)
    assert cards.evaluate_all(keys) == ["demo-2", "demo-3"]
    assert cards.evaluate_all(marks) == [None, "demo-3"]


def test_the_open_child_finishing_leaves_the_other_running_cards_in_place(harness):
    root = harness.state_root("open-finishes")
    started = "2026-01-02T0{}:00:00Z"
    log = root.write_log("demo-1.log", "first line\n")
    entries = {
        n: {"slot": n - 1, "project": "demo", "child": n, "started": started.format(n)}
        for n in (1, 2)
    }
    for number in (1, 2):
        root.insert_child(
            id=f"demo-{number}", number=number, project="demo", kind="issue", slot=number - 1,
            state="running", started_at=started.format(number),
            child_log=str(log) if number == 1 else None,
        )
    root.write_status(
        size=2, busy={0: ("demo", 1), 1: ("demo", 2)}, children=[entries[1], entries[2]]
    )
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")
    page.locator('section[data-part="running"] [data-key="demo-1"] a[href]').click()

    shown = page.locator('section[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("first line")
    other = 'section[data-part="running"] [data-key="demo-2"]'
    page.evaluate(
        """(other) => {
            document.querySelector(other).mark = 'other';
            document.querySelector('section[data-part="open-child"] pre[data-log]').mark = 'log';
        }""",
        other,
    )

    # The open Child ends, so its card leaves Running and its row joins History.
    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.write_status(size=2, busy={1: ("demo", 2)}, children=[entries[2]])
    expect(page.locator('section[data-part="running"] [data-key="demo-1"]')).to_have_count(
        0, timeout=10_000
    )
    expect(page.locator('section[data-part="history"] [data-key="demo-1"]')).to_have_count(1)

    assert page.evaluate("(o) => document.querySelector(o).mark", other) == "other"
    assert shown.evaluate("el => el.mark") == "log"
    expect(shown).to_contain_text("first line")


def test_the_open_childs_card_changing_keeps_its_log_scroll_and_selection(harness):
    root = harness.state_root("open-card-changes")
    started = "2026-01-02T0{}:00:00Z"
    log = root.write_log("demo-1.log", "".join(f"line {n}\n" for n in range(300)))
    entries = {
        n: {"slot": n - 1, "project": "demo", "child": n, "started": started.format(n)}
        for n in (1, 2)
    }
    for number in (1, 2):
        root.insert_child(
            id=f"demo-{number}", number=number, project="demo", kind="issue", slot=number - 1,
            state="running", started_at=started.format(number),
            child_log=str(log) if number == 1 else None,
        )
    root.write_status(
        size=2, busy={0: ("demo", 1), 1: ("demo", 2)}, children=[entries[1], entries[2]]
    )
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")
    page.locator('section[data-part="running"] [data-key="demo-1"] a[href]').click()

    shown = page.locator('section[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("line 299")
    first = 'section[data-part="running"] [data-key="demo-1"]'
    second = 'section[data-part="running"] [data-key="demo-2"]'
    # Scrolled off the bottom, as a log pinned to its bottom would not show a lost scroll.
    state = page.evaluate(
        """([first, second]) => {
            const log = document.querySelector('section[data-part="open-child"] pre[data-log]');
            log.scrollTop = 200;
            const text = log.firstChild;
            getSelection().setBaseAndExtent(text, 0, text, 20);
            log.mark = 'log';
            document.querySelector(first).mark = 'first';
            document.querySelector(second).mark = 'second';
            return [log.scrollTop, getSelection().toString()];
        }""",
        [first, second],
    )
    scrolled, selected = state
    assert scrolled > 0 and selected.strip(), state

    # A phase chip joins only the open Child's card, so that card's markup changes around its log.
    root.events.execute(
        "INSERT INTO events (id, at, kind, project, child_id, event) VALUES (?, ?, ?, ?, ?, ?)",
        ("box-1", "2026-01-02T03:30:00Z", "box-started", "demo", "demo-1", '{"phase":"review"}'),
    )
    expect(page.locator(first + " .chip")).to_have_text("review", timeout=10_000)

    kept = page.evaluate(
        """([first, second]) => {
            const log = document.querySelector('section[data-part="open-child"] pre[data-log]');
            return [
                document.querySelector(first).mark, log.mark, log.scrollTop,
                getSelection().toString(), document.querySelector(second).mark,
            ];
        }""",
        [first, second],
    )
    assert kept == ["first", "log", scrolled, selected, "second"], kept


def test_a_slot_taken_and_freed_updates_only_that_slots_card(harness):
    root = harness.state_root("slots-keyed")
    root.write_status(size=3)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    cards = page.locator('section[data-part="slots"] li[data-key]')
    marks = "els => els.map((el) => el.mark)"
    expect(cards).to_have_count(3)
    assert cards.evaluate_all("els => els.map((el) => el.dataset.key)") == ["0", "1", "2"]
    mark_all = """() => document.querySelectorAll('section[data-part="slots"] li[data-key]')
        .forEach((el) => { el.mark = el.dataset.key; })"""
    page.evaluate(mark_all)

    slots = page.locator('section[data-part="slots"] ul')
    idle = slots.get_attribute("style")

    # A busy card is wider than "free", so the list's `--slot-width` changes with it; the
    # headline changes too, but it is not a Slot card.
    root.write_status(size=3, busy={1: ("demo", 2)})
    expect(cards.nth(1)).not_to_contain_text("free", timeout=10_000)
    taken = slots.get_attribute("style")
    assert taken != idle, (idle, taken)
    marked = cards.evaluate_all(marks)
    assert marked == ["0", None, "2"], marked
    page.evaluate(mark_all)

    root.write_status(size=3)
    expect(cards.nth(1)).to_contain_text("free", timeout=10_000)
    assert slots.get_attribute("style") == idle, (idle, slots.get_attribute("style"))
    marked = cards.evaluate_all(marks)
    assert marked == ["0", None, "2"], marked


def test_focus_stays_on_a_log_tab_activated_by_keyboard(harness):
    root = harness.state_root("log-tab")
    child_log = root.write_log("demo-1.log", "child line\n")
    pass_log = root.write_log("demo-1-pass-1.log", "pass line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(child_log),
        pass_logs=json.dumps([str(pass_log)]),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")
    page.locator('section[data-part="slots"] a[href]').click()

    tabs = 'section[data-part="open-child"] ul[aria-label="Logs"] a'
    tab = page.locator(tabs, has_text="Pass log 1")
    expect(tab).to_be_visible()
    href = tab.get_attribute("href")
    tab.focus()
    page.keyboard.press("Enter")
    expect(page.locator(tabs, has_text="Pass log 1")).to_have_attribute("aria-current", "page")

    focused = page.evaluate(
        "[document.activeElement.localName, document.activeElement.getAttribute('href')]"
    )
    assert focused == ["a", href], focused


def test_focus_stays_on_a_history_filter_activated_by_keyboard(harness):
    root = harness.state_root("history-filter")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="ended",
        started_at="2026-01-02T03:00:00Z", ended_at="2026-01-02T03:10:00Z", outcome="merged",
    )
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    filters = 'section[data-part="history"] > p a'
    filter_link = page.locator(filters, has_text="demo")
    expect(filter_link).to_be_visible()
    href = filter_link.get_attribute("href")
    filter_link.focus()
    page.keyboard.press("Enter")
    expect(page.locator(filters, has_text="demo")).to_have_attribute("aria-current", "true")

    focused = page.evaluate(
        "[document.activeElement.localName, document.activeElement.getAttribute('href')]"
    )
    assert focused == ["a", href], focused


def test_focus_stays_on_a_look_entry_activated_by_keyboard(harness):
    root = harness.state_root("look-entry")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    menu = page.locator('details[data-part="look"]')
    menu.locator("summary").click()
    entry = menu.locator("a:not([aria-current])").first
    expect(entry).to_be_visible()
    href = entry.get_attribute("href")
    entry.focus()
    page.keyboard.press("Enter")
    expect(page.locator(f'details[data-part="look"] a[href="{href}"]')).to_have_attribute(
        "aria-current", "true"
    )

    focused = page.evaluate(
        "[document.activeElement.localName, document.activeElement.getAttribute('href')]"
    )
    assert focused == ["a", href], focused


def test_focus_moves_to_the_log_view_when_a_running_card_is_opened_by_keyboard(harness):
    root = harness.state_root("open-card")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    card = page.locator('[data-part="running"] a[href*="open=demo-1"]')
    expect(card).to_be_visible()
    card.focus()
    page.keyboard.press("Enter")
    shown = page.locator('[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("first line")

    expect(shown).to_be_focused()


def test_focus_returns_to_the_card_when_an_open_child_is_closed_by_keyboard(harness):
    root = harness.state_root("close-card")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/?open=demo-1")

    close = page.locator('[data-part="open-child"] a.close')
    expect(close).to_be_visible()
    close.focus()
    page.keyboard.press("Enter")
    card = page.locator('[data-part="running"] a[href*="open=demo-1"]')
    expect(card).to_be_visible()

    expect(card).to_be_focused()
    assert card.evaluate("e => e.matches(':focus-visible')")


def test_focus_on_the_card_shows_no_ring_after_a_mouse_close_of_a_link_reached_by_keyboard(harness):
    root = harness.state_root("close-card-mouse")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/?open=demo-1")

    close = page.locator('[data-part="open-child"] a.close')
    expect(close).to_be_visible()
    # The ring carries over only from a link already showing one, so Close is first reached by keyboard.
    close.focus()
    page.keyboard.press("Shift+Tab")
    page.keyboard.press("Tab")
    close.click()
    card = page.locator('[data-part="running"] a[href*="open=demo-1"]')
    expect(card).to_be_visible()

    expect(card).to_be_focused()
    assert not card.evaluate("e => e.matches(':focus-visible')")


def test_clicking_an_open_cards_run_line_closes_it_and_clicking_it_again_reopens_it(harness):
    root = harness.state_root("close-card-run-line")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/?open=demo-1")

    section = page.locator('[data-part="open-child"]')
    expect(section.locator("pre[data-log]")).to_contain_text("first line")
    page.locator('[data-part="running"] :is(a:has(.run-line), a.card-open)').click()
    expect(section).to_have_count(0)

    page.locator('[data-part="running"] :is(a:has(.run-line), a.card-open)').click()
    expect(section.locator("pre[data-log]")).to_contain_text("first line")


def test_focus_on_the_card_shows_no_ring_after_a_mouse_close_from_its_run_line_reached_by_keyboard(harness):
    root = harness.state_root("close-card-run-line-mouse")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/?open=demo-1")

    run_line = page.locator('[data-part="running"] :is(a:has(.run-line), a.card-open)')
    expect(run_line).to_be_visible()
    # The ring carries over only from a link already showing one, so the run line is first reached by keyboard.
    run_line.focus()
    page.keyboard.press("Shift+Tab")
    page.keyboard.press("Tab")
    run_line.click()
    card = page.locator('[data-part="running"] a[href*="open=demo-1"]')
    expect(card).to_be_visible()

    expect(card).to_be_focused()
    assert not card.evaluate("e => e.matches(':focus-visible')")


def test_focus_moves_to_the_log_view_when_a_slot_card_is_activated_by_keyboard(harness):
    root = harness.state_root("slot-card")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    slot = page.locator('[data-part="slots"] a[href*="open=demo-1"]')
    expect(slot).to_be_visible()
    slot.focus()
    page.keyboard.press("Enter")
    shown = page.locator('[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("first line")

    expect(shown).to_be_focused()
    assert shown.evaluate("e => e.matches(':focus-visible')")


def test_focus_on_the_log_view_shows_no_ring_after_a_mouse_click_on_a_slot_card_reached_by_keyboard(harness):
    root = harness.state_root("slot-card-mouse")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    slot = page.locator('[data-part="slots"] a[href*="open=demo-1"]')
    expect(slot).to_be_visible()
    # The ring carries over only from a link already showing one, so the card is first reached by keyboard.
    slot.focus()
    page.keyboard.press("Shift+Tab")
    page.keyboard.press("Tab")
    slot.click()
    shown = page.locator('[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("first line")

    expect(shown).to_be_focused()
    assert not shown.evaluate("e => e.matches(':focus-visible')")


def slot_click_fixture(harness, name, reduced_motion, logless=()):
    """Six running Children in a short viewport, so the open one's log view starts below the fold;
    returns the page and the last Child's Slot card. Children in `logless` get no log file."""
    root = harness.state_root(name)
    started = "2026-01-02T03:00:00Z"
    children = []
    for n in range(1, 7):
        log = None if n in logless else root.write_log(f"demo-{n}.log", f"line of child {n}\n")
        root.insert_child(
            id=f"demo-{n}", number=n, project="demo", kind="issue", slot=n - 1, state="running",
            started_at=started, **({} if log is None else {"child_log": str(log)}),
        )
        children.append({"slot": n - 1, "project": "demo", "child": n, "started": started})
    root.write_status(size=6, busy={n - 1: ("demo", n) for n in range(1, 7)}, children=children)
    url = harness.serve_with_actions(root)
    page = harness.page(width=320, reduced_motion=reduced_motion)
    page.set_viewport_size({"width": 320, "height": 300})
    page.goto(url + "/")
    expect(page.get_by_text("Times are in UTC.")).to_have_count(0, timeout=10_000)
    page.state_root = root  # for tests that change the State after the page has loaded
    return page, page.locator('[data-part="slots"] a[href*="open=demo-6"]')


# Records, every frame, the scroll position and where the open log view and its Running card sit.
RECORD_FRAMES = """
window.__frames = [];
const record = () => {
  const log = document.querySelector('[data-part="open-child"] pre[data-log]');
  const card = log && log.closest('[data-part="running"] > ul > li');
  window.__frames.push([
    scrollY, log ? log.getBoundingClientRect().top : null, card ? card.getBoundingClientRect().top : null,
  ]);
  requestAnimationFrame(record);
};
record();
"""


def test_clicking_a_slot_card_scrolls_the_running_card_to_the_top_and_focuses_the_log_view(harness):
    page, slot = slot_click_fixture(harness, "slot-scroll", reduced_motion=False)
    expect(slot).to_be_visible()
    slot.scroll_into_view_if_needed()  # Playwright's own scroll, so `start` is read after it
    start = page.evaluate("scrollY")
    page.evaluate(RECORD_FRAMES)
    slot.click()
    shown = page.locator('[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("line of child 6")
    expect(shown).to_be_focused()
    page.wait_for_function(
        "(() => { const f = window.__frames.at(-1); return f[2] !== null && Math.abs(f[2]) <= 1; })()",
        timeout=10_000,
    )

    frames = page.evaluate("window.__frames")
    arrived = [f for f in frames if f[1] is not None]
    assert arrived[0][1] >= 300, f"the log view began in view: {arrived[0]}"
    final = frames[-1][0]
    assert final > start, frames
    assert any(start < f[0] < final for f in frames), f"the scroll was a single jump: {frames}"
    assert abs(frames[-1][2]) <= 1, f"the Running card is not at the top: {frames[-1]}"


def test_with_reduced_motion_emulated_the_slot_card_scroll_is_instant(harness):
    page, slot = slot_click_fixture(harness, "slot-scroll-instant", reduced_motion=True)
    expect(slot).to_be_visible()
    slot.scroll_into_view_if_needed()  # Playwright's own scroll, so `start` is read after it
    start = page.evaluate("scrollY")
    page.evaluate(RECORD_FRAMES)
    slot.click()
    shown = page.locator('[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("line of child 6")
    expect(shown).to_be_focused()
    page.wait_for_timeout(500)

    frames = page.evaluate("window.__frames")
    arrived = [f for f in frames if f[1] is not None]
    # The swap and the scroll land in one frame, so the card is never painted away from the top.
    assert abs(arrived[0][2]) <= 1, f"the Running card was painted off the top: {arrived[0]}"
    final = frames[-1][0]
    assert final > start, frames
    assert all(f[0] == final for f in arrived), f"the scroll glided: {arrived}"
    assert abs(frames[-1][2]) <= 1, f"the Running card is not at the top: {frames[-1]}"


def test_opening_a_child_from_its_running_card_leaves_the_scroll_position_alone(harness):
    page, _ = slot_click_fixture(harness, "running-no-scroll", reduced_motion=False)
    card = page.locator('[data-part="running"] a[href*="open=demo-6"]')
    card.scroll_into_view_if_needed()
    before = page.evaluate("scrollY")
    assert before > 0, "the Running card was already at the top"
    page.evaluate(RECORD_FRAMES)
    card.click()
    shown = page.locator('[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("line of child 6")
    expect(shown).to_be_focused()
    page.wait_for_timeout(500)

    positions = {f[0] for f in page.evaluate("window.__frames")}
    assert positions == {before}, f"the page scrolled from {before}: {positions}"


def test_loading_the_ledger_with_a_child_open_does_not_scroll(harness):
    page, _ = slot_click_fixture(harness, "load-open-no-scroll", reduced_motion=False)
    page.goto(page.url.rstrip("/") + "/?open=demo-6")
    shown = page.locator('[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("line of child 6")
    assert shown.evaluate("el => el.getBoundingClientRect().top >= innerHeight"), (
        "the log view is in view: scrolled on load, or the fixture is too short"
    )
    page.evaluate(RECORD_FRAMES)
    # One observed 5 s refresh tick, which is what would scroll if the load path did.
    with page.expect_response(lambda r: "open=demo-6" in r.url and "tz=" in r.url, timeout=10_000):
        pass
    page.evaluate("new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")
    page.wait_for_timeout(200)

    positions = {f[0] for f in page.evaluate("window.__frames")}
    assert positions == {0}, f"the page scrolled on load: {positions}"


def test_clicking_the_slot_card_of_the_child_already_open_scrolls_its_running_card_to_the_top(harness):
    page, slot = slot_click_fixture(harness, "slot-scroll-already-open", reduced_motion=True)
    page.goto(page.url.rstrip("/") + "/?open=demo-6")
    shown = page.locator('[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("line of child 6")
    assert shown.evaluate("el => el.getBoundingClientRect().top >= innerHeight"), (
        "the log view is in view: scrolled on load, or the fixture is too short"
    )
    slot.click()
    expect(shown).to_be_focused()
    card = page.locator('[data-part="running"] > ul > li').filter(has=shown)
    assert abs(card.evaluate("el => el.getBoundingClientRect().top")) <= 1


def test_clicking_the_slot_card_of_a_child_that_finished_shows_its_log_in_history(harness):
    page, slot = slot_click_fixture(harness, "slot-click-finished", reduced_motion=True)
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    expect(slot).to_be_visible()
    # The page still shows the Slot card; the click's response finds the Child in History.
    root = page.state_root
    root.end_child("demo-6", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.write_status(size=6, busy={n - 1: ("demo", n) for n in range(1, 6)})
    slot.click()
    shown = page.locator('[data-part="history"] pre[data-log]')
    expect(shown).to_contain_text("line of child 6")
    expect(shown).to_be_focused()
    expect(shown).to_be_in_viewport()
    assert errors == [], errors


def test_focus_stays_on_the_look_menu_through_the_first_refresh(harness):
    root = harness.state_root("look-menu")
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    # The first refresh adds `tz`, dropping the UTC note, which swaps the whole page, Look menu
    # included. Hold its fetch until focus is set, so it cannot land first.
    held = []
    page.route("**/*tz=*", lambda route: held.append(route))
    page.goto(url + "/")
    summary = page.locator('details[data-part="look"] summary')
    summary.focus()
    page.evaluate("window.__old = document.activeElement")
    while not held:
        page.wait_for_timeout(50)
    expect(page.get_by_text("Times are in UTC.")).to_have_count(1)
    held[0].continue_()

    expect(page.get_by_text("Times are in UTC.")).to_have_count(0, timeout=10_000)

    assert page.evaluate("!window.__old.isConnected"), "the menu was not swapped"
    expect(summary).to_be_focused()


def test_focus_stays_on_a_link_through_a_refresh_that_swaps_the_whole_page(harness):
    root = harness.state_root("whole-page")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z",
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    held = []
    page.route("**/*tz=*", lambda route: held.append(route))
    page.goto(url + "/")
    link = page.locator('[data-part="slots"] a[href]').first
    href = link.get_attribute("href")
    link.focus()
    page.evaluate("window.__old = document.activeElement")
    while not held:
        page.wait_for_timeout(50)
    expect(page.get_by_text("Times are in UTC.")).to_have_count(1)
    held[0].continue_()

    expect(page.get_by_text("Times are in UTC.")).to_have_count(0, timeout=10_000)

    assert page.evaluate("!window.__old.isConnected"), "the page was not swapped"
    focused = page.evaluate(
        "[document.activeElement.localName, document.activeElement.getAttribute('href')]"
    )
    # The refresh adds `tz` to every link.
    assert focused[0] == "a" and without_tz(focused[1]) == without_tz(href), focused


def test_focus_moved_during_a_clicks_fetch_is_left_alone(harness):
    root = harness.state_root("focus-moved")
    for number, project in enumerate(["demo", "other"], start=1):
        root.insert_child(
            id=f"{project}-1", number=number, project=project, kind="issue", slot=0, state="ended",
            started_at="2026-01-02T03:00:00Z", ended_at="2026-01-02T03:10:00Z", outcome="merged",
        )
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")
    expect(page.get_by_text("Times are in UTC.")).to_have_count(0, timeout=10_000)

    # Only the click's request is held; a tick's, for the same address, goes through.
    held = []
    page.route("**/*project=demo*", lambda route: route.continue_() if held else held.append(route))
    filters = '[data-part="history"] > p a'
    page.locator(filters, has_text="demo").focus()
    page.keyboard.press("Enter")
    while not held:
        page.wait_for_timeout(50)
    page.locator(filters, has_text="other").focus()
    held[0].continue_()

    expect(page.locator(filters, has_text="demo")).to_have_attribute("aria-current", "true")
    focused = page.evaluate("[document.activeElement.localName, document.activeElement.textContent]")
    assert focused[0] == "a" and "other" in focused[1], focused


def test_focus_moves_into_the_open_child_when_it_has_no_log_view(harness):
    root = harness.state_root("open-card-no-log")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z",
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    card = page.locator('[data-part="running"] a[href*="open=demo-1"]')
    expect(card).to_be_visible()
    card.focus()
    page.keyboard.press("Enter")
    expect(page.locator('[data-part="open-child"]')).to_be_visible()

    inside = page.evaluate("document.activeElement.closest('[data-part=open-child]') !== null")
    assert inside, page.evaluate("document.activeElement.outerHTML")


def test_clicking_a_slot_card_of_a_child_with_no_log_view_focuses_the_open_child(harness):
    page, slot = slot_click_fixture(harness, "slot-scroll-no-log", reduced_motion=True, logless={6})
    expect(slot).to_be_visible()
    slot.click()
    expect(page.locator('[data-part="open-child"]')).to_be_visible()
    expect(page.locator('[data-part="open-child"] pre[data-log]')).to_have_count(0)

    inside = page.evaluate("document.activeElement.closest('[data-part=open-child]') !== null")
    assert inside, page.evaluate("document.activeElement.outerHTML")
    expect(page.locator(":focus")).to_be_in_viewport()


def test_focus_goes_to_the_look_summary_when_a_mouse_click_shuts_the_menu(harness):
    root = harness.state_root("look-entry-mouse")
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    menu = page.locator('details[data-part="look"]')
    menu.locator("summary").click()
    entry = menu.locator("a:not([aria-current])").first
    expect(entry).to_be_visible()
    href = entry.get_attribute("href")
    entry.click()
    expect(page.locator(f'details[data-part="look"] a[href="{href}"]')).to_have_attribute(
        "aria-current", "true"
    )

    expect(menu).not_to_have_attribute("open", "")
    expect(menu.locator("summary")).to_be_focused()


def test_focus_still_moves_to_the_log_view_when_a_tick_supersedes_the_clicks_fetch(harness):
    root = harness.state_root("tick-over-click")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")
    expect(page.get_by_text("Times are in UTC.")).to_have_count(0, timeout=10_000)

    # Only the click's request is held: the tick's, for the same address, goes through.
    held = []
    page.route(
        "**/*open=demo-1*",
        lambda route: route.continue_() if held else held.append(route),
    )
    card = page.locator('[data-part="running"] a[href*="open=demo-1"]')
    card.focus()
    page.keyboard.press("Enter")
    while not held:
        page.wait_for_timeout(50)
    page.evaluate("document.dispatchEvent(new Event('visibilitychange'))")

    shown = page.locator('[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("first line")
    expect(shown).to_be_focused()


def open_child_with_a_log(harness, name):
    """Serves one running Child with a log; returns the log and the Dashboard's base URL."""
    root = harness.state_root(name)
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    return log, harness.serve_with_actions(root)


def open_child_at(harness, name, suffix):
    """Opens the Child from its Slot link, then loads its address with `suffix` appended.

    The clock is fake, so the intervals pass at once instead of costing the test their length.
    Returns the log, the page and the open log's `pre`."""
    log, url = open_child_with_a_log(harness, name)
    page = harness.page(width=800)
    page.clock.install()
    page.goto(url + "/")
    page.locator('section[data-part="slots"] a[href]').click()
    page.wait_for_url("**open=*")
    page.goto(page.url + suffix)
    shown = page.locator('section[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("first line")
    return log, page, shown


def test_paused_updates_make_no_requests_and_do_not_tick_times(harness):
    log, page, shown = open_child_at(harness, "paused", "&live=off")

    # Only fetches count: the document load and the favicon are the browser's own.
    fetched = []
    page.on(
        "request",
        lambda request: request.resource_type in ("fetch", "xhr") and fetched.append(request.url),
    )
    page.evaluate("document.querySelector('[data-ago]').textContent = 'stale'")
    with log.open("a") as appended:
        appended.write("second line\n")
    page.clock.run_for(11_000)
    page.wait_for_timeout(500)

    assert fetched == [], fetched
    assert "second line" not in shown.inner_text()
    stamped = page.locator("[data-ago]").inner_text()
    assert stamped == "stale", stamped


def test_resuming_updates_restarts_refresh_log_follow_and_ticking_times(harness):
    log, page, shown = open_child_at(harness, "resumed", "&live=off")

    page.evaluate("window.__loaded = true")
    # The click follows the log once itself; wait that out so a later `/log/` is the interval's.
    with page.expect_response(lambda response: "/log/" in response.url):
        page.get_by_role("link", name="Resume updates").click()
    # The click is a swap, so the timers must pick the address up without a reload.
    expect(page.get_by_role("link", name="Pause updates")).to_be_visible()
    assert page.evaluate("window.__loaded === true"), "the page reloaded"

    fetched = []
    page.on(
        "request",
        lambda request: request.resource_type in ("fetch", "xhr") and fetched.append(request.url),
    )
    page.evaluate("document.querySelector('[data-ago]').textContent = 'stale'")
    with log.open("a") as appended:
        appended.write("second line\n")
    page.clock.run_for(11_000)

    expect(shown).to_contain_text("second line")
    expect(page.locator("[data-ago]")).not_to_have_text("stale")
    assert any("/log/" in request for request in fetched), fetched
    assert any("tz=" in request for request in fetched), fetched


def test_the_first_live_value_decides_for_the_server_and_the_script_alike(harness):
    _, page, shown = open_child_at(harness, "first-live", "&live=on&live=off")
    expect(page.get_by_role("link", name="Pause updates")).to_be_visible()

    fetched = []
    page.on(
        "request",
        lambda request: request.resource_type in ("fetch", "xhr") and fetched.append(request.url),
    )
    page.evaluate("document.querySelector('[data-ago]').textContent = 'stale'")
    page.clock.run_for(11_000)

    expect(page.locator("[data-ago]")).not_to_have_text("stale")
    assert fetched, "the header says live but the script made no request"


def test_the_scripts_duration_wording_is_the_servers(harness):
    """Both wordings are held to the table the server's own test reads, so a ticking time never
    flickers between two."""
    cases = json.loads(Path(os.environ["KATABATIC_DURATIONS"]).read_text())
    url = harness.serve_with_actions(harness.state_root("durations"))
    page = harness.page(width=800)
    page.clock.install()
    page.goto(url + "/")
    # A fixed time keeps the age each element is given equal to the age the tick computes.
    now = 1_800_000_000
    page.clock.set_fixed_time(now)
    page.evaluate(
        """([now, cases]) => {
            const box = document.createElement('div');
            box.id = 'duration-cases';
            for (const c of cases) {
                for (const name of ['since', 'ago']) {
                    const el = document.createElement('span');
                    el.dataset[name] = now - c.seconds;
                    el.className = name;
                    box.append(el);
                }
            }
            document.body.append(box);
        }""",
        [now, cases],
    )
    page.clock.run_for(1_000)
    expect(page.locator("#duration-cases .since").last).not_to_be_empty()

    shown = iter(
        page.evaluate("[...document.querySelectorAll('#duration-cases span')].map(el => el.textContent)")
    )
    wrong = []
    for case in cases:
        for want in (case["compact"], "Status written " + case["ago"]):
            got = next(shown)
            if got != want:
                wrong.append(f"{case['seconds']}s: {got!r} is not {want!r}")
    assert not wrong, wrong


def child_id(number):
    """An identity of the shape `before` and `through` accept (a version 7 UUID)."""
    return f"01900000-0000-7000-8000-{number:012x}"


def seeded_history(root, count):
    """`count` ended Children numbered 1 to N, each ending an hour after the one before."""
    start = datetime(2026, 1, 1, tzinfo=timezone.utc)
    stamp = lambda moment: moment.strftime("%Y-%m-%dT%H:%M:%SZ")
    for number in range(1, count + 1):
        began = start + timedelta(hours=number)
        root.insert_child(
            id=child_id(number), number=number, project="demo", kind="issue", slot=0,
            state="ended", started_at=stamp(began),
            ended_at=stamp(began + timedelta(minutes=30)), outcome="complete",
        )


# These pages are short, so the Older link is in view at once; without this the scroll would load it.
NO_SCROLL_LOADING = "delete window.IntersectionObserver"
HISTORY_KEYS = """() => [...document.querySelectorAll('section[data-part="history"] [data-key]')]
    .map((el) => el.dataset.key)"""


def test_the_older_link_loads_older_rows_in_place_and_keeps_focus_in_history(harness):
    root = harness.state_root("older")
    seeded_history(root, 8)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.add_init_script(NO_SCROLL_LOADING)
    page.goto(url + "/?size=3")
    page.evaluate("window.__loaded = true")
    assert page.evaluate(HISTORY_KEYS) == [child_id(n) for n in (8, 7, 6)]

    page.locator("a[data-older]").focus()
    page.keyboard.press("Enter")

    rows = page.locator('section[data-part="history"] [data-key]')
    expect(rows).to_have_count(6, timeout=10_000)
    assert page.evaluate(HISTORY_KEYS) == [child_id(n) for n in range(8, 2, -1)]
    assert page.evaluate("window.__loaded === true"), "the page reloaded"
    assert f"through={child_id(3)}" in page.url and "before=" not in page.url, page.url
    assert page.evaluate(
        "!!document.activeElement.closest('section[data-part=\"history\"]')"
    ), "focus left History"


def test_loaded_older_rows_survive_a_refresh_and_a_reload(harness):
    root = harness.state_root("older-kept")
    seeded_history(root, 8)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.add_init_script(NO_SCROLL_LOADING)
    page.goto(url + "/?size=3")
    page.locator("a[data-older]").focus()
    page.keyboard.press("Enter")
    rows = page.locator('section[data-part="history"] [data-key]')
    expect(rows).to_have_count(6, timeout=10_000)

    # A timed refresh keeps the address's `through`, so the loaded rows stay.
    headline = page.locator('section[data-part="headline"] p')
    root.write_status(size=2, busy={0: ("demo", 1)})
    expect(headline).to_have_text("One of two slots in use.", timeout=10_000)
    assert page.evaluate(HISTORY_KEYS) == [child_id(n) for n in range(8, 2, -1)]

    page.reload()
    assert page.evaluate(HISTORY_KEYS) == [child_id(n) for n in range(8, 2, -1)]
    assert page.locator("a[data-older]").get_attribute("href").endswith(f"before={child_id(3)}")

    # Loading again replaces `through` rather than adding a second one.
    page.locator("a[data-older]").focus()
    page.keyboard.press("Enter")
    expect(rows).to_have_count(8, timeout=10_000)
    assert page.url.count("through=") == 1 and f"through={child_id(1)}" in page.url, page.url


def test_scrolling_the_older_link_into_view_loads_older_rows_in_place(harness):
    root = harness.state_root("older-scroll")
    seeded_history(root, 30)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/?size=20")
    page.evaluate("window.__loaded = true")
    link = page.locator("a[data-older]")
    assert page.evaluate("document.querySelector('a[data-older]').getBoundingClientRect().top > innerHeight + 400")
    page.wait_for_timeout(500)
    assert len(page.evaluate(HISTORY_KEYS)) == 20, "loaded before the link neared the view"

    link.scroll_into_view_if_needed()

    rows = page.locator('section[data-part="history"] [data-key]')
    expect(rows).to_have_count(30, timeout=10_000)
    assert page.evaluate("window.__loaded === true"), "the page reloaded"
    assert f"through={child_id(1)}" in page.url, page.url
    assert page.evaluate("document.activeElement === document.body"), "scrolling moved focus"


def test_a_load_is_announced_in_a_polite_live_region(harness):
    root = harness.state_root("older-announce")
    seeded_history(root, 8)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.add_init_script(NO_SCROLL_LOADING)
    page.goto(url + "/?size=3")
    page.locator("a[data-older]").focus()
    page.keyboard.press("Enter")
    expect(page.locator('section[data-part="history"] [data-key]')).to_have_count(6, timeout=10_000)

    live = page.locator('[aria-live="polite"]')
    expect(live).to_have_text("Loaded 3 older Children.", timeout=10_000)
    assert page.evaluate("!document.querySelector('[aria-live]').closest('[data-part]')"), "inside a swapped part"


def test_a_load_that_runs_into_the_cap_announces_the_cap(harness):
    root = harness.state_root("older-capped")
    seeded_history(root, 1001)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.add_init_script(NO_SCROLL_LOADING)
    page.goto(url + "/?size=1000")
    rows = page.locator('section[data-part="history"] [data-key]')
    expect(rows).to_have_count(1000)

    page.locator("a[data-older]").focus()
    page.keyboard.press("Enter")

    live = page.locator('[aria-live="polite"]')
    expect(live).to_have_text("History shows at most 1000 Children at once.", timeout=10_000)
    expect(rows).to_have_count(1000)
    assert page.evaluate(
        "!!document.activeElement.closest('section[data-part=\"history\"]')"
    ), "focus left History"


def _count_requests_failing(page, needle):
    """Abort every request whose URL contains `needle`, counting them."""
    seen = []

    def handle(route):
        seen.append(route.request.url)
        route.abort()

    page.route(f"**/*{needle}*", handle)
    return seen


def test_a_failed_older_fetch_is_not_retried_back_to_back(harness):
    root = harness.state_root("older-down")
    seeded_history(root, 30)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/?size=20")
    seen = _count_requests_failing(page, "before=")

    page.locator("a[data-older]").scroll_into_view_if_needed()
    page.wait_for_timeout(2_000)

    assert len(seen) == 1, f"{len(seen)} older fetches in 2 s"
    assert len(page.evaluate(HISTORY_KEYS)) == 20


def test_failed_refreshes_after_an_older_fetch_are_not_retried_back_to_back(harness):
    root = harness.state_root("older-refresh-down")
    seeded_history(root, 30)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/?size=20")
    seen = _count_requests_failing(page, "through=")

    page.locator("a[data-older]").scroll_into_view_if_needed()
    page.wait_for_timeout(2_000)

    # One more is allowed for a timed tick refresh landing in the window; the regressed loop made hundreds.
    assert 1 <= len(seen) <= 4, f"{len(seen)} refreshes in 2 s"
    assert len(page.evaluate(HISTORY_KEYS)) == 20


def test_older_rows_load_once_the_server_is_back(harness):
    root = harness.state_root("older-back")
    seeded_history(root, 30)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/?size=20")
    seen = _count_requests_failing(page, "before=")

    page.locator("a[data-older]").scroll_into_view_if_needed()
    for _ in range(50):
        if seen:
            break
        page.wait_for_timeout(100)
    assert seen, "no older fetch was attempted"
    page.unroute("**/*before=*")

    # The link stays in view and unchanged, so only the delayed retry starts the load again.
    rows = page.locator('section[data-part="history"] [data-key]')
    expect(rows).to_have_count(30, timeout=15_000)
    assert "through=" in page.url, page.url


# Every transition that starts or ends on the open Child's log view, whatever its property.
RECORD_SHADES = """() => {
  window.shades = [];
  for (const type of ['transitionrun', 'transitionend']) {
    document.addEventListener(type, (event) => {
      if (event.target.matches('section[data-part="open-child"]')) {
        window.shades.push({
          type, property: event.propertyName, connected: event.target.isConnected,
        });
      }
    }, true);
  }
}"""


def shade_fixture(harness, name):
    """One running Child with a long log; the root has a free Slot a refresh can take."""
    root = harness.state_root(name)
    log = root.write_log("demo-1.log", "".join(f"line {n}\n" for n in range(40)))
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=3, busy={0: ("demo", 1)}, children=[running])
    return root, running


def test_opening_a_child_runs_a_height_transition_that_ends_at_its_full_size(harness):
    root, _ = shade_fixture(harness, "shade-open")
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    expect(page.locator('section[data-part="slots"] a[href]')).to_have_count(1)

    page.evaluate(RECORD_SHADES)
    page.locator('section[data-part="slots"] a[href]').click()
    section = page.locator('section[data-part="open-child"]')
    expect(section).to_have_count(1)
    page.wait_for_function(
        "window.shades.some(e => e.type === 'transitionend' && e.property === 'height')",
        timeout=3_000,
    )

    events = page.evaluate("window.shades")
    assert {"type": "transitionrun", "property": "height", "connected": True} in events, events
    # The page's own listener on the section runs after this capture-phase one.
    page.wait_for_function(
        "!document.querySelector('section[data-part=\"open-child\"]').hasAttribute('style')",
        timeout=3_000,
    )
    height = section.evaluate("el => el.getBoundingClientRect().height")

    page.reload()
    expect(section).to_have_count(1)
    unshaded = section.evaluate("el => el.getBoundingClientRect().height")
    assert height == unshaded, f"shaded {height}, as loaded {unshaded}"


def test_closing_a_child_runs_the_height_transition_back_before_its_log_view_is_removed(harness):
    root, _ = shade_fixture(harness, "shade-close")
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    page.locator('section[data-part="slots"] a[href]').click()
    section = page.locator('section[data-part="open-child"]')
    expect(section).to_have_count(1)
    page.wait_for_function(
        "!document.querySelector('section[data-part=\"open-child\"]').hasAttribute('style')",
        timeout=3_000,
    )

    page.evaluate(RECORD_SHADES)
    page.locator('section[data-part="open-child"] a.close').click()
    expect(section).to_have_count(0)

    events = page.evaluate("window.shades")
    ran = {"type": "transitionrun", "property": "height", "connected": True}
    ended = {"type": "transitionend", "property": "height", "connected": True}
    assert ran in events, events
    assert ended in events, events


def test_closing_a_child_from_its_run_line_runs_the_height_transition_back(harness):
    root, _ = shade_fixture(harness, "shade-close-run-line")
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    page.locator('section[data-part="slots"] a[href]').click()
    section = page.locator('section[data-part="open-child"]')
    expect(section).to_have_count(1)
    page.wait_for_function(
        "!document.querySelector('section[data-part=\"open-child\"]').hasAttribute('style')",
        timeout=3_000,
    )

    page.evaluate(RECORD_SHADES)
    page.locator('[data-part="running"] :is(a:has(.run-line), a.card-open)').click()
    expect(section).to_have_count(0)

    events = page.evaluate("window.shades")
    ran = {"type": "transitionrun", "property": "height", "connected": True}
    ended = {"type": "transitionend", "property": "height", "connected": True}
    assert ran in events, events
    assert ended in events, events


def test_a_refresh_with_the_child_still_open_runs_no_transition(harness):
    root, running = shade_fixture(harness, "shade-refresh")
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    page.locator('section[data-part="slots"] a[href]').click()
    section = page.locator('section[data-part="open-child"]')
    expect(section).to_have_count(1)
    page.wait_for_function(
        "!document.querySelector('section[data-part=\"open-child\"]').hasAttribute('style')",
        timeout=3_000,
    )

    page.evaluate(RECORD_SHADES)
    root.write_status(size=3, busy={0: ("demo", 1), 1: ("other", 1)}, children=[running])
    slots = page.locator('section[data-part="slots"] li')
    expect(slots.filter(has_text="other")).to_have_count(1, timeout=10_000)
    # A shade would start on the frame after the swap.
    page.wait_for_timeout(500)

    assert page.evaluate("window.shades") == []
    expect(section).to_have_count(1)


def test_loading_the_ledger_with_a_child_open_runs_no_transition(harness):
    root, running = shade_fixture(harness, "shade-load")
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    href = page.locator('section[data-part="slots"] a[href]').get_attribute("href")

    page.add_init_script(f"({RECORD_SHADES})()")
    page.goto(url + "/" + href.lstrip("/"))
    section = page.locator('section[data-part="open-child"]')
    expect(section).to_have_count(1)

    # The page also refreshes on load, so a first change seen proves a timed refresh has run.
    root.write_status(size=3, busy={0: ("demo", 1), 1: ("other", 1)}, children=[running])
    slots = page.locator('section[data-part="slots"] li')
    expect(slots.filter(has_text="other")).to_have_count(1, timeout=10_000)
    page.wait_for_timeout(500)

    assert page.evaluate("window.shades") == []
    expect(section).to_have_count(1)


def test_with_reduced_motion_emulated_opening_and_closing_run_no_transition(harness):
    root, _ = shade_fixture(harness, "shade-reduced")
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=True)
    page.goto(url + "/")
    expect(page.locator('section[data-part="slots"] a[href]')).to_have_count(1)

    page.evaluate(RECORD_SHADES)
    page.locator('section[data-part="slots"] a[href]').click()
    section = page.locator('section[data-part="open-child"]')
    expect(section).to_have_count(1)
    page.locator('section[data-part="open-child"] a.close').click()
    expect(section).to_have_count(0)
    page.wait_for_timeout(500)

    assert page.evaluate("window.shades") == []


def test_a_slot_taken_between_refreshes_fades_in_only_that_slots_card(harness):
    root = harness.state_root("slots-fade")
    root.write_status(size=3)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    record_fades(page)
    page.goto(url + "/")
    cards = page.locator('section[data-part="slots"] li[data-key]')
    expect(cards).to_have_count(3)

    root.write_status(size=3, busy={1: ("demo", 2)})
    expect(cards.nth(1)).not_to_contain_text("free", timeout=10_000)

    seen = fades(page)
    assert seen == [{"key": "1", "part": "slots", "name": "fade-in"}], seen


def test_a_child_starting_fades_in_its_new_running_card(harness):
    root = harness.state_root("running-fade")
    started = "2026-01-02T0{}:00:00Z"
    entries = {
        n: {"slot": n - 1, "project": "demo", "child": n, "started": started.format(n)}
        for n in (1, 2, 3)
    }
    for number in (1, 3):
        root.insert_child(
            id=f"demo-{number}", number=number, project="demo", kind="issue", slot=number - 1,
            state="running", started_at=started.format(number),
        )
    root.write_status(
        size=3, busy={0: ("demo", 1), 2: ("demo", 3)}, children=[entries[1], entries[3]]
    )
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    record_fades(page)
    page.goto(url + "/")
    cards = page.locator('section[data-part="running"] li[data-key]')
    expect(cards).to_have_count(2)

    root.insert_child(
        id="demo-2", number=2, project="demo", kind="issue", slot=1, state="running",
        started_at=started.format(2),
    )
    root.write_status(
        size=3, busy={0: ("demo", 1), 1: ("demo", 2), 2: ("demo", 3)},
        children=[entries[1], entries[2], entries[3]],
    )
    expect(cards).to_have_count(3, timeout=10_000)

    seen = [f for f in fades(page) if f["part"] == "running"]
    assert seen == [{"key": "demo-2", "part": "running", "name": "fade-in"}], seen


def test_a_child_finishing_fades_in_its_new_history_row(harness):
    root = harness.state_root("history-fade")
    started = "2026-01-02T0{}:00:00Z"
    entries = {
        n: {"slot": n - 1, "project": "demo", "child": n, "started": started.format(n)}
        for n in (1, 2)
    }
    for number in (1, 2):
        root.insert_child(
            id=f"demo-{number}", number=number, project="demo", kind="issue", slot=number - 1,
            state="running", started_at=started.format(number),
        )
    # A row of the same day, so the new row joins History's keyed list under the same day heading.
    root.insert_child(
        id="demo-9", number=9, project="demo", kind="issue", slot=2, state="ended",
        started_at="2026-01-02T05:00:00Z", ended_at="2026-01-02T08:00:00Z", outcome="complete",
    )
    root.write_status(size=3, busy={0: ("demo", 1), 1: ("demo", 2)}, children=list(entries.values()))
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    record_fades(page)
    page.goto(url + "/")
    history = page.locator('section[data-part="history"] [data-key]')
    expect(history).to_have_count(1)

    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.write_status(size=3, busy={1: ("demo", 2)}, children=[entries[2]])
    expect(history).to_have_count(2, timeout=10_000)

    seen = [f for f in fades(page) if f["part"] in ("running", "history") and f["name"] == "fade-in"]
    assert seen == [{"key": "demo-1", "part": "history", "name": "fade-in"}], seen


def test_the_only_running_child_finishing_fades_in_the_first_history_row(harness):
    root = harness.state_root("history-first-row-fade")
    entry = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z"}
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T01:00:00Z",
    )
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[entry])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    record_fades(page)
    page.goto(url + "/")
    expect(page.locator('section[data-part="running"] li[data-key]')).to_have_count(1)
    expect(page.locator('section[data-part="history"]')).to_contain_text("No Child has finished yet")

    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.write_status(size=2, busy={}, children=[])
    history = page.locator('section[data-part="history"] [data-key]')
    expect(history).to_have_count(1, timeout=10_000)

    seen = [f for f in fades(page) if f["part"] == "history" and f["name"] == "fade-in"]
    assert seen == [{"key": "demo-1", "part": "history", "name": "fade-in"}], seen


def test_the_only_running_child_finishing_fades_out_its_card_before_nothing_is_running_shows(harness):
    root = harness.state_root("last-running-fade-out")
    entry = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z"}
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T01:00:00Z",
    )
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[entry])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    record_departures(page)
    page.goto(url + "/")
    running = page.locator('section[data-part="running"]')
    expect(running.locator("li[data-key]")).to_have_count(1)

    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.write_status(size=2, busy={}, children=[])
    expect(running).to_contain_text("Nothing is running", timeout=10_000)

    seen = departures(page)
    mine = [d for d in seen if d["key"] == "demo-1" and d["part"] == "running"]
    assert [(d["event"], d["name"]) for d in mine] == [
        ("animationstart", "fade-out"),
        ("removed", None),
    ], seen
    assert mine[1]["at"] - mine[0]["at"] >= 100, mine


def test_a_failed_refresh_during_a_fade_out_does_not_strand_the_part_without_its_swap(harness):
    root = harness.state_root("fade-out-then-failed-refresh")
    entry = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z"}
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T01:00:00Z",
    )
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[entry])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    running = page.locator('section[data-part="running"]')
    expect(running.locator("li[data-key]")).to_have_count(1)
    # The moment the card starts fading, a click-driven refresh starts and its fetch fails: it
    # is the latest refresh, yet it never swaps anything. Every later fetch fails too, so only
    # the fading refresh's own swap can show "Nothing is running."
    page.evaluate(
        """
        const observer = new MutationObserver(() => {
            if (!document.querySelector('[data-fade="out"]')) return;
            observer.disconnect();
            window.fetch = () => Promise.reject(new TypeError('offline'));
            const link = document.createElement('a');
            link.href = '/';
            document.body.append(link);
            link.click();
            link.remove();
        });
        observer.observe(document.body, { subtree: true, attributes: true, attributeFilter: ['data-fade'] });
        """
    )

    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.write_status(size=2, busy={}, children=[])
    expect(running).to_contain_text("Nothing is running", timeout=10_000)


def test_a_finished_childs_running_card_fades_out_before_it_is_removed(harness):
    root = harness.state_root("running-fade-out")
    started = "2026-01-02T0{}:00:00Z"
    entries = {
        n: {"slot": n - 1, "project": "demo", "child": n, "started": started.format(n)}
        for n in (1, 2)
    }
    for number in (1, 2):
        root.insert_child(
            id=f"demo-{number}", number=number, project="demo", kind="issue", slot=number - 1,
            state="running", started_at=started.format(number),
        )
    root.insert_child(
        id="demo-9", number=9, project="demo", kind="issue", slot=2, state="ended",
        started_at="2026-01-02T05:00:00Z", ended_at="2026-01-02T08:00:00Z", outcome="complete",
    )
    root.write_status(size=3, busy={0: ("demo", 1), 1: ("demo", 2)}, children=list(entries.values()))
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    record_departures(page)
    page.goto(url + "/")
    running = page.locator('section[data-part="running"] li[data-key]')
    expect(running).to_have_count(2)

    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.write_status(size=3, busy={1: ("demo", 2)}, children=[entries[2]])
    expect(running).to_have_count(1, timeout=10_000)

    seen = departures(page)
    mine = [d for d in seen if d["key"] == "demo-1" and d["part"] == "running"]
    # No animationend is seen: the card is removed as its animation finishes, so the event reaches
    # a node that is no longer on the page.
    assert [(d["event"], d["name"]) for d in mine] == [
        ("animationstart", "fade-out"),
        ("removed", None),
    ], seen
    # The card kept its place at the top while it faded, rather than being moved below the other.
    assert mine[0]["index"] == 0, mine
    assert mine[1]["at"] - mine[0]["at"] >= 100, mine
    arrived = [d for d in seen if d["part"] == "history" and d["event"] == "animationstart"]
    assert [(d["key"], d["name"]) for d in arrived] == [("demo-1", "fade-in")], seen


def test_focus_moves_to_the_history_link_when_a_fading_running_card_is_removed(harness):
    root = harness.state_root("running-fade-out-focus")
    started = "2026-01-02T0{}:00:00Z"
    entries = {
        n: {"slot": n - 1, "project": "demo", "child": n, "started": started.format(n)}
        for n in (1, 2)
    }
    for number in (1, 2):
        root.insert_child(
            id=f"demo-{number}", number=number, project="demo", kind="issue", slot=number - 1,
            state="running", started_at=started.format(number),
        )
    root.write_status(size=3, busy={0: ("demo", 1), 1: ("demo", 2)}, children=list(entries.values()))
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li[data-key="demo-1"]')
    expect(card).to_have_count(1)
    link = card.locator("a[href]").first
    href = link.get_attribute("href")
    link.focus()

    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.write_status(size=3, busy={1: ("demo", 2)}, children=[entries[2]])
    expect(page.locator('section[data-part="history"] [data-key="demo-1"]')).to_have_count(
        1, timeout=10_000
    )
    expect(card).to_have_count(0, timeout=10_000)

    focused = page.evaluate(
        "[document.activeElement.localName, document.activeElement.getAttribute('href'),"
        " !!document.activeElement.closest('section[data-part=\"history\"]')]"
    )
    assert focused == ["a", href, True], focused


def test_focus_stays_on_a_history_link_when_the_history_swaps_whole_after_a_fade(harness):
    root = harness.state_root("history-swap-focus")
    # A full page of ended Children from one day: a Child finishing on a later day adds a day
    # heading, so reconcile gives up, and the row that finished first drops off the page, so the
    # swap waits for that row's fade-out.
    for number in range(1, 101):
        root.insert_child(
            id=f"demo-{number:03}", number=number, project="demo", kind="issue", slot=1,
            state="ended", started_at="2026-01-02T10:00:00Z",
            ended_at=f"2026-01-02T{10 + number // 60:02}:{number % 60:02}:00Z", outcome="complete",
        )
    root.insert_child(
        id="demo-999", number=999, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-03T12:00:00Z",
    )
    entry = {"slot": 0, "project": "demo", "child": 999, "started": "2026-01-03T12:00:00Z"}
    root.write_status(size=3, busy={0: ("demo", 999)}, children=[entry])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    history = page.locator('section[data-part="history"]')
    expect(history.locator("li[data-key]")).to_have_count(100)
    link = history.locator('li[data-key="demo-050"] a[href]').first
    href = link.get_attribute("href")
    link.focus()

    root.end_child("demo-999", state="ended", ended_at="2026-01-03T12:30:00Z", outcome="complete")
    root.write_status(size=3)
    expect(history.locator('[data-key="demo-999"]')).to_have_count(1, timeout=10_000)
    expect(history.locator('[data-key="demo-001"]')).to_have_count(0, timeout=10_000)

    focused = page.evaluate(
        "[document.activeElement.localName, document.activeElement.getAttribute('href'),"
        " !!document.activeElement.closest('section[data-part=\"history\"]')]"
    )
    assert focused == ["a", href, True], focused


def test_focus_moves_to_the_history_link_when_the_history_swaps_whole_after_a_fade(harness):
    root = harness.state_root("history-swap-running-focus")
    for number in range(1, 101):
        root.insert_child(
            id=f"demo-{number:03}", number=number, project="demo", kind="issue", slot=1,
            state="ended", started_at="2026-01-02T10:00:00Z",
            ended_at=f"2026-01-02T{10 + number // 60:02}:{number % 60:02}:00Z", outcome="complete",
        )
    root.insert_child(
        id="demo-999", number=999, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-03T12:00:00Z",
    )
    entry = {"slot": 0, "project": "demo", "child": 999, "started": "2026-01-03T12:00:00Z"}
    root.write_status(size=3, busy={0: ("demo", 999)}, children=[entry])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li[data-key="demo-999"]')
    expect(card).to_have_count(1)
    link = card.locator("a[href]").first
    href = link.get_attribute("href")
    link.focus()

    root.end_child("demo-999", state="ended", ended_at="2026-01-03T12:30:00Z", outcome="complete")
    root.write_status(size=3)
    history = page.locator('section[data-part="history"]')
    expect(history.locator('[data-key="demo-999"]')).to_have_count(1, timeout=10_000)
    expect(card).to_have_count(0, timeout=10_000)
    expect(history.locator('[data-key="demo-001"]')).to_have_count(0, timeout=10_000)

    focused = page.evaluate(
        "[document.activeElement.localName, document.activeElement.getAttribute('href'),"
        " !!document.activeElement.closest('section[data-part=\"history\"]')]"
    )
    assert focused == ["a", href, True], focused


def test_reduced_motion_runs_no_fade_and_changes_show_at_once(harness):
    root = harness.state_root("reduced-no-fade")
    started = "2026-01-02T0{}:00:00Z"
    entries = {
        n: {"slot": n - 1, "project": "demo", "child": n, "started": started.format(n)}
        for n in (1, 2)
    }
    for number in (1, 2):
        root.insert_child(
            id=f"demo-{number}", number=number, project="demo", kind="issue", slot=number - 1,
            state="running", started_at=started.format(number),
        )
    root.insert_child(
        id="demo-9", number=9, project="demo", kind="issue", slot=2, state="ended",
        started_at="2026-01-02T05:00:00Z", ended_at="2026-01-02T08:00:00Z", outcome="complete",
    )
    root.write_status(size=3, busy={0: ("demo", 1), 1: ("demo", 2)}, children=list(entries.values()))
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    record_fades(page)
    page.goto(url + "/")
    running = page.locator('section[data-part="running"] li[data-key]')
    history = page.locator('section[data-part="history"] [data-key]')
    slots = page.locator('section[data-part="slots"] li[data-key]')
    expect(running).to_have_count(2)
    expect(slots.nth(2)).to_contain_text("free")

    # One refresh both takes the third Slot and finishes the first Child.
    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.write_status(size=3, busy={1: ("demo", 2), 2: ("demo", 3)}, children=[entries[2]])
    expect(slots.nth(2)).not_to_contain_text("free", timeout=10_000)
    # Removed in the same refresh that took the Slot: no card lingers to fade out.
    assert running.count() == 1 and history.count() == 2, (running.count(), history.count())
    assert page.locator("[data-fade]").count() == 0
    assert fades(page) == [], fades(page)


def test_loading_the_ledger_runs_no_fade(harness):
    root = harness.state_root("load-no-fade")
    root.write_status(size=3)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    record_fades(page)

    # The refresh made on load is held back until the status has changed, so it finds a card to
    # swap in: a page that only matched what it rendered would not show a load fade.
    def change_status(route):
        if route.request.resource_type == "fetch" and not changed:
            changed.append(True)
            root.write_status(size=3, busy={1: ("demo", 2)})
        route.continue_()

    changed = []
    page.route("**/*tz=*", change_status)
    # The page is asked for with its `tz`, as the Ledger's own refresh does: without it the server
    # adds a UTC note outside the parts, the load refresh swaps the whole body, and no keyed diff
    # (so no fade) could happen there whatever the gate does.
    page.goto("about:blank")
    offset = int(page.evaluate("-new Date().getTimezoneOffset()"))
    page.goto(f"{url}/?tz={offset}")
    cards = page.locator('section[data-part="slots"] li[data-key]')
    expect(cards.nth(1)).not_to_contain_text("free", timeout=10_000)
    assert changed, "the load refresh never ran"

    # Past the next timed refresh too.
    page.wait_for_timeout(5_500)
    seen = fades(page)
    assert seen == [], seen


def test_a_running_cards_changing_log_does_not_fade_it(harness):
    root = harness.state_root("running-peek")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T01:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    record_fades(page)
    page.goto(url + "/")
    peek = page.locator('section[data-part="running"] pre.peek')
    expect(peek).to_contain_text("first line")

    with log.open("a") as appended:
        appended.write("second line\n")
    expect(peek).to_contain_text("second line", timeout=10_000)

    seen = [f for f in fades(page) if f["part"] == "running"]
    assert seen == [], seen


def test_a_page_loaded_hidden_runs_no_fade_when_first_shown(harness):
    root = harness.state_root("hidden-load-no-fade")
    root.write_status(size=3)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    record_fades(page)
    # Reads as hidden until the test flips the flag, from before the page's own scripts run.
    page.add_init_script(
        """
        window.__hidden = true;
        Object.defineProperty(document, 'visibilityState', {
            get: () => (window.__hidden ? 'hidden' : 'visible'),
        });
        """
    )
    # Asked for with its `tz`, as in test_loading_the_ledger_runs_no_fade: otherwise the first
    # refresh swaps the whole body and no keyed diff (so no fade) could happen whatever the gate does.
    page.goto("about:blank")
    offset = int(page.evaluate("-new Date().getTimezoneOffset()"))
    page.goto(f"{url}/?tz={offset}")
    # Changed while the page sat hidden, so the first refresh once shown finds a card to swap in.
    root.write_status(size=3, busy={1: ("demo", 2)})
    page.evaluate(
        "window.__hidden = false; document.dispatchEvent(new Event('visibilitychange'))"
    )
    cards = page.locator('section[data-part="slots"] li[data-key]')
    expect(cards.nth(1)).not_to_contain_text("free", timeout=10_000)

    page.wait_for_timeout(500)
    seen = fades(page)
    assert seen == [], seen


def test_a_project_glyph_shows_its_wording_on_hover_and_on_keyboard_focus(harness):
    root = harness.state_root("glyph-tip")
    description = harness.applied_build(root)
    root.write_status(size=1, projects=[{"name": "demo"}])
    url = harness.serve(root, description)
    page = harness.page(width=320)
    page.goto(url + "/")
    place = page.locator('section[data-part="projects"] li', has_text="demo")
    check = place.get_by_role("button", name="Check for work now")
    pause = place.get_by_role("button", name="Pause", exact=True)

    def tip(button):
        """The wording drawn after the button, and whether its box lies inside the viewport."""
        return button.evaluate(
            """(el) => {
                const after = getComputedStyle(el, '::after');
                if (after.content === 'none' || after.content === 'normal') return null;
                // A pseudo-element has no box to ask for; rebuild it from the computed size, as it
                // sits above the button, its left edges aligned with the button's.
                const box = el.getBoundingClientRect();
                const edges = (a, b) => parseFloat(after[a]) + parseFloat(after[b]);
                const grown = after.boxSizing === 'border-box';
                const width = parseFloat(after.width)
                    + (grown ? 0 : edges('paddingLeft', 'paddingRight') + edges('borderLeftWidth', 'borderRightWidth'));
                const height = parseFloat(after.height)
                    + (grown ? 0 : edges('paddingTop', 'paddingBottom') + edges('borderTopWidth', 'borderBottomWidth'));
                const left = box.left;
                const top = box.top - parseFloat(after.marginBottom) - height;
                return {
                    content: after.content,
                    inside: left >= 0 && top >= 0 && left + width <= innerWidth
                        && top + height <= innerHeight,
                    left, top, width, viewport: innerWidth,
                };
            }"""
        )

    for button in (check, pause):
        box = button.bounding_box()
        assert box["width"] >= 24 and box["height"] >= 24, box
    assert tip(check) is None, "a tip shows before the button is hovered or focused"
    check.hover()
    shown = tip(check)
    assert shown and shown["content"] == '"Check for work now"', shown
    assert shown["inside"], shown

    # Check is disabled with Katabatic down, so a Tab from the Project's link focuses Pause by
    # keyboard, as :focus-visible needs.
    page.mouse.move(0, 400)
    assert tip(check) is None, "the tip stayed after the pointer left"
    place.get_by_role("link", name="demo", exact=True).focus()
    page.keyboard.press("Tab")
    assert page.evaluate("document.activeElement.getAttribute('aria-label')") == "Pause"
    shown = tip(pause)
    assert shown and shown["content"] == '"Pause"', shown
    assert shown["inside"], shown


# The link's box and its row's, then both again with the hidden wording out of the layout, beside
# the wording's own box and style.
EXTERNAL_LINK_BOXES = """(el) => {
    const hidden = el.querySelector('span.visually-hidden');
    const boxes = () => [el, el.closest('li')].map((e) => {
        const r = e.getBoundingClientRect();
        return [r.x, r.y, r.width, r.height];
    });
    const own = hidden.getBoundingClientRect();
    const style = getComputedStyle(hidden);
    const wording = { width: own.width, height: own.height, position: style.position,
        text: hidden.textContent };
    const shown = boxes();
    hidden.style.display = 'none';
    return { shown, without: boxes(), wording,
        sideways: document.documentElement.scrollWidth > innerWidth };
}"""


def test_the_external_links_hidden_wording_changes_no_look_and_only_they_open_a_new_tab(harness):
    root = harness.state_root("external-links")
    root.write_status(
        size=1, projects=[{"name": "demo", "tracker": {"name": "github", "scope": "example/demo"}}]
    )
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="ended",
        started_at="2026-01-02T01:00:00Z", ended_at="2026-01-02T01:30:00Z",
        outcome="complete", issue="201", pr_url="https://example.com/demo/pull/1",
    )
    url = harness.serve_with_actions(root)
    page = harness.page(width=320)
    row = page.locator('section[data-part="history"] li')
    links = {"PR": row.locator("a[data-pr]"), "#201": row.locator('a[href*="/issues/201"]')}

    page.goto(url + "/")
    looks = page.locator('details[data-part="look"] a').evaluate_all("(as) => as.map((a) => a.href)")
    assert len(looks) > 1, looks

    for look in looks:
        for theme in ("light", "dark"):
            joint = "&" if "?" in look else "?"
            page.goto(f"{look}{joint}theme={theme}")
            where = f"{look}, {theme}"
            for text, link in links.items():
                assert link.get_attribute("target") == "_blank", (where, text)
                assert link.get_attribute("rel") == "noopener noreferrer", (where, text)
                expect(
                    page.get_by_role("link", name=f"{text} (opens in a new tab)", exact=True)
                ).to_have_count(1)
                found = link.evaluate(EXTERNAL_LINK_BOXES)
                assert found["shown"] == found["without"], (where, text, found)
                wording = found["wording"]
                assert wording["text"] == " (opens in a new tab)", (where, wording)
                assert wording["position"] == "absolute", (where, text, wording)
                assert wording["width"] <= 1 and wording["height"] <= 1, (where, text, wording)
                assert not found["sideways"], (where, text)

    # Only the two links to other sites leave the page; the Child's own link opens it in place.
    page.goto(url + "/")
    assert page.locator("a[target]").count() == 2
    opener = page.locator("a[data-open]")
    assert opener.get_attribute("target") is None
    page.evaluate("window.__loaded = true")
    opener.click()
    expect(page.locator('section[data-part="history"] li.open')).to_have_count(1)
    assert "open=demo-1" in page.url, page.url
    assert page.evaluate("window.__loaded === true"), "the page reloaded"
    assert page.locator("a[target]").count() == 2


def test_pressing_pause_pauses_the_project_and_its_place_then_offers_resume(harness):
    root = harness.state_root("glyph-pause")
    description = harness.applied_build(root)
    root.write_status(size=1, projects=[{"name": "demo"}])
    url = harness.serve(root, description)
    page = harness.page(width=800)
    page.goto(url + "/")
    place = page.locator('section[data-part="projects"] li', has_text="demo")
    pause_file = root.path / "projects" / "demo" / "pause.json"

    def eventually(check, failure):
        """Waits for `check`, as the form's POST may land after `click()` returns."""
        deadline = time.monotonic() + 10
        while not check():
            assert time.monotonic() < deadline, failure
            time.sleep(0.05)

    place.get_by_role("button", name="Pause", exact=True).click()
    eventually(pause_file.exists, "pressing Pause wrote no pause file")

    # The Ledger shows only what Katabatic writes to status.json, and no Katabatic runs here; so
    # the test writes the status Katabatic would, once it has read the pause.
    ends = json.loads(pause_file.read_text())["ends"]
    root.write_status(size=1, projects=[{"name": "demo", "pause": {"ends": ends}}])
    resume = place.get_by_role("button", name="Resume", exact=True)
    expect(resume).to_have_count(1, timeout=10_000)
    assert place.get_by_role("button", name="Pause", exact=True).count() == 0
    assert "Paused" in place.inner_text(), place.inner_text()

    resume.click()
    eventually(lambda: not pause_file.exists(), "pressing Resume left the pause file")
    root.write_status(size=1, projects=[{"name": "demo"}])
    expect(place.get_by_role("button", name="Pause", exact=True)).to_have_count(1, timeout=10_000)
    assert place.get_by_role("button", name="Resume", exact=True).count() == 0


# A Child the abort form can name: the Dashboard takes only an identity of this shape.
CHILD = "01968a3c-0000-7000-8000-000000000001"


def abortable_running_child(harness, name):
    """A Running card whose Abort is enabled: actions on, and the State root's lock held, as
    Katabatic holds it. Returns (root, log, url, lock); the lock lasts as long as `lock` is open."""
    root = harness.state_root(name)
    description = harness.applied_build(root)
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id=CHILD, number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T01:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z"}
    root.write_status(size=1, busy={0: ("demo", 1)}, children=[running])
    lock = (root.path / "katabatic.lock").open("w")
    fcntl.lockf(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    return root, log, harness.serve(root, description), lock


def test_abort_stays_at_the_end_of_a_wrapped_run_line_clear_of_the_timer_at_320_pixels(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-narrow")
    # A waiting note and a phase chip are the longest things a run line can carry.
    running = {
        "slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z",
        "kind": "work", "issue": "201", "waiting": {"reset": "2026-01-02T05:00:00Z"},
    }
    root.write_status(size=1, busy={0: ("demo", 1)}, children=[running])
    root.events.execute(
        "INSERT INTO events (id, at, kind, project, child_id, event) VALUES (?, ?, ?, ?, ?, ?)",
        ("box-1", "2026-01-02T01:30:00Z", "box-started", "demo", CHILD, '{"phase":"review"}'),
    )
    page = harness.page(width=320)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li[data-key]')
    line = card.locator(".run-line")
    abort = line.get_by_role("button", name="Abort", exact=True)
    expect(line.locator(".chip")).to_have_text("review")
    expect(line.locator(".note")).to_be_visible()
    expect(abort).to_be_visible()

    width = page.evaluate("document.documentElement.scrollWidth")
    assert width <= 320, f"scrolls sideways: scrollWidth {width} > innerWidth 320"
    outer, button, since = card.bounding_box(), abort.bounding_box(), line.locator(".since").bounding_box()
    assert button["x"] >= outer["x"], (button, outer)
    assert button["x"] + button["width"] <= outer["x"] + outer["width"], (button, outer)
    clear_beside = button["x"] >= since["x"] + since["width"] - 0.5
    clear_below = button["y"] >= since["y"] + since["height"] - 0.5
    assert clear_beside or clear_below, f"Abort overlaps the timer: {button} {since}"
    rights = line.evaluate(
        """(line) => [...line.querySelectorAll(':scope > *')]
          .map((item) => item.getBoundingClientRect().right)"""
    )
    assert rights[-1] == max(rights), f"Abort is not the line's rightmost item: {rights}"


def test_abort_opens_its_dialog_modally_and_leaves_the_card_as_it_was(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-opens")
    page = harness.page(width=800)
    card = page.locator('section[data-part="running"] li[data-key]')
    dialog = card.locator("dialog")
    abort = card.get_by_role("button", name="Abort", exact=True)

    for opened in (False, True):
        page.goto(url + (f"/?open={CHILD}" if opened else "/"))
        before = page.url
        expect(dialog).to_have_count(1)
        assert not dialog.evaluate("(d) => d.matches(':modal')")
        abort.click()
        expect(dialog).to_be_visible()
        assert dialog.evaluate("(d) => d.matches(':modal')"), "not modal"
        assert page.url == before, page.url
        assert page.locator('section[data-part="open-child"]').count() == (1 if opened else 0)


def test_escape_and_cancel_shut_the_abort_dialog_and_return_focus_to_abort(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-closes")
    page = harness.page(width=800)
    card = page.locator('section[data-part="running"] li[data-key]')
    dialog = card.locator("dialog")
    abort = card.get_by_role("button", name="Abort", exact=True)
    page.goto(url + "/")

    for shut in (lambda: page.keyboard.press("Escape"), lambda: dialog.get_by_role("button", name="Cancel").click()):
        abort.click()
        expect(dialog).to_be_visible()
        expect(dialog.get_by_role("button", name="Abort this Child")).to_be_focused()
        shut()
        expect(dialog).to_be_hidden()
        assert not dialog.evaluate("(d) => d.open")
        expect(abort).to_be_focused()


def test_a_timed_refresh_that_swaps_the_card_leaves_its_abort_dialog_open_with_focus_inside(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-refresh")
    page = harness.page(width=800)
    page.clock.install()
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li[data-key]')
    dialog = card.locator("dialog")
    peek = card.locator("pre.peek")
    abort = card.get_by_role("button", name="Abort", exact=True)
    expect(peek).to_contain_text("first line")
    abort.click()
    expect(dialog).to_be_visible()
    submit = dialog.get_by_role("button", name="Abort this Child")
    expect(submit).to_be_focused()
    page.evaluate("document.querySelector('dialog').kept = true")

    # The peek changes, so the refresh swaps the whole card around the open dialog.
    with log.open("a") as appended:
        appended.write("second line\n")
    page.clock.run_for(11_000)
    expect(peek).to_contain_text("second line")

    assert page.evaluate("document.querySelector('dialog').kept === true"), "the dialog was replaced"
    assert dialog.evaluate("(d) => d.open && d.matches(':modal')"), "the dialog was shut or lost its modality"
    expect(submit).to_be_focused()

    # Pressing Escape lands focus on the Abort button the refresh put there.
    page.keyboard.press("Escape")
    expect(dialog).to_be_hidden()
    expect(abort).to_be_focused()


def test_submitting_the_abort_dialog_asks_for_the_abort_and_the_card_shows_the_answer(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-asked")
    page = harness.page(width=800)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li[data-key]')
    card.get_by_role("button", name="Abort", exact=True).click()
    card.get_by_role("button", name="Abort this Child").click()

    page.wait_for_url(f"**abort={CHILD}*")
    expect(card).to_contain_text("Abort asked", timeout=10_000)
    expect(card.locator("dialog")).to_be_hidden()


def test_a_child_finishing_while_its_abort_dialog_is_open_takes_the_dialog_with_its_card(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-finished")
    page = harness.page(width=800)
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.clock.install()
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li[data-key]')
    card.get_by_role("button", name="Abort", exact=True).click()
    expect(card.locator("dialog")).to_be_visible()

    root.end_child(CHILD, state="ended", ended_at="2026-01-02T01:30:00Z", outcome="complete")
    root.write_status(size=1)
    page.clock.run_for(11_000)
    expect(card).to_have_count(0)
    assert page.locator("dialog").count() == 0
    assert errors == [], errors


def test_the_abort_buttons_name_no_html_command_and_the_script_opens_the_dialog(harness):
    # Safari before 26.2 ignores commandfor, so a button using it would do nothing there: the
    # script must be what opens the dialog, in Chromium as well.
    root, log, url, lock = abortable_running_child(harness, "abort-no-command")
    page = harness.page(width=800)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li[data-key]')
    dialog = card.locator("dialog")
    glyph = card.locator("button.glyph[data-abort]")
    expect(glyph).to_have_count(1)
    assert glyph.get_attribute("data-abort") == dialog.get_attribute("id")
    assert card.locator("[commandfor], [command]").count() == 0, card.inner_html()
    glyph.click()
    expect(dialog).to_be_visible()
    assert dialog.evaluate("(d) => d.matches(':modal')"), "not modal"


def test_the_abort_glyph_is_disabled_while_katabatic_is_not_running(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-disabled")
    lock.close()
    page = harness.page(width=800)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li[data-key]')
    glyph = card.locator("button.glyph[data-abort]")
    expect(glyph).to_be_disabled()
    glyph.click(force=True)
    # A click reaching the drawing inside the disabled button still bubbles to the script.
    glyph.locator("svg").dispatch_event("click")
    assert not card.locator("dialog").evaluate("(d) => d.open"), "a disabled glyph opened the dialog"


TESTS = [
    test_the_ledger_loads_at_320_pixels_with_reduced_motion,
    test_a_slot_taken_between_refreshes_shows_without_a_reload,
    test_the_apps_ledger_has_one_top_level_heading_and_named_sections_at_320_pixels,
    test_the_apps_ledger_pages_older_history_in_place,
    test_a_running_cards_link_covers_its_line_and_not_its_peek_in_the_apps_ledger,
    test_with_actions_off_the_apps_ledger_offers_no_project_controls_and_carries_no_token,
    test_with_actions_off_every_move_to_and_from_the_ledger_is_in_app,
    test_back_to_a_ledger_the_server_now_draws_loads_the_page_again,
    test_focus_stays_on_a_focused_link_through_a_timed_refresh,
    test_focus_moves_to_the_history_link_when_a_fading_running_card_is_removed,
    test_the_open_childs_log_follows_appended_lines,
    test_history_and_events_do_not_scroll_sideways_at_320_pixels,
    test_abort_stays_at_the_end_of_a_wrapped_run_line_clear_of_the_timer_at_320_pixels,
    test_a_project_filtered_history_stacks_its_event_rows_at_320_pixels,
    test_history_and_events_cells_wrap_instead_of_cutting_text_off,
    test_every_header_control_is_reachable_at_320_pixels,
    test_the_events_page_draws_the_feed_in_the_browsers_time_zone,
    test_the_events_page_has_one_top_level_heading_and_named_sections_at_320_pixels,
    test_moving_between_events_and_projects_is_in_place_and_back_and_forward_follow,
    test_a_pause_written_to_a_project_shows_on_the_open_projects_page_without_a_reload,
    test_the_projects_page_has_one_top_level_heading_and_named_sections_at_320_pixels,
    test_following_a_child_link_from_the_events_page_is_in_place_and_its_open_log_follows_appended_lines,
    test_a_childs_readable_pass_log_in_the_app_appends_a_row_as_the_log_grows,
    test_a_childs_page_has_one_top_level_heading_and_named_sections_at_320_pixels,
    test_a_child_the_dashboard_has_no_record_of_says_no_such_page_in_the_app,
    test_a_settings_blocks_copy_button_puts_its_snippet_on_the_clipboard_and_says_so_for_a_moment,
    test_a_remembered_look_and_theme_are_on_the_root_element_at_the_first_frame,
    test_with_nothing_remembered_the_configured_look_applies_and_a_remembered_ledger_beats_it,
    test_a_look_in_the_link_applies_to_that_visit_and_leaves_the_remembered_one,
    test_the_events_page_does_not_read_the_theme_from_the_query,
    test_choosing_a_look_applies_without_a_page_load_and_a_new_tab_opens_in_it,
    test_a_modified_click_on_a_look_follows_the_link_and_leaves_this_page_and_the_choice,
    test_the_theme_switch_cycles_in_place_and_a_new_tab_opens_in_the_theme,
    test_choosing_on_a_look_in_the_link_makes_it_the_readers_choice,
    test_links_to_pages_not_yet_moved_carry_the_look_and_theme_in_force,
    test_with_actions_on_the_projects_page_is_drawn_in_place_like_with_actions_off,
    test_with_actions_on_the_projects_page_offers_check_now_and_try_again_only_to_a_backing_off_project,
    test_check_now_turns_into_a_pending_mark_at_once_then_shows_taken_up_without_changing_the_card,
    test_a_refused_request_shows_its_reason_in_place_and_a_silent_one_goes_stale,
    test_a_request_asked_while_katabatic_is_not_running_says_so_in_place,
    test_pause_with_a_typed_length_shows_paused_as_the_answer_arrives_and_resume_shows_not_paused,
    test_a_half_typed_pause_length_and_its_focus_survive_several_updates,
    test_a_bad_pause_length_shows_its_reason_in_place_and_keeps_what_was_typed,
    test_a_pause_from_a_stale_page_shows_its_reason_in_place,
    test_a_pause_the_dashboard_does_not_answer_says_so_in_place,
    test_a_pause_the_dashboard_cannot_write_says_so_in_place,
    test_a_pause_with_no_description_to_read_its_rules_from_says_so_in_place,
    test_pending_and_refused_pauses_are_announced_in_the_cards_status_region,
    test_keyboard_focus_stays_on_a_pending_control_and_on_the_one_that_replaces_it,
    test_a_pause_or_resume_made_elsewhere_shows_within_about_a_second_with_actions_on,
    test_a_status_katabatic_rewrites_in_a_later_second_without_the_pause_leaves_a_pause_from_the_page_paused,
    test_a_pause_undone_elsewhere_shows_within_about_a_second_without_a_status_write,
    test_a_disabled_project_offers_neither_pause_nor_resume,
    test_every_look_in_every_theme_paints_the_events_page_as_the_server_drew_it,
    test_an_event_recorded_while_the_events_page_is_open_shows_without_a_reload,
    test_an_open_event_row_and_a_focused_link_survive_a_live_update,
    test_following_a_filter_and_an_older_link_moves_the_events_page_without_a_reload,
    test_back_and_forward_show_a_still_current_events_page_at_once,
    test_back_to_an_events_page_whose_version_has_moved_waits_for_its_fresh_copy,
    test_back_restores_the_scroll_position_the_events_page_was_left_at,
    test_going_back_and_at_once_forward_leaves_the_events_page_on_show_where_it_is,
    test_following_the_events_link_from_the_events_page_adds_no_history_entry,
    test_a_reloaded_events_page_returns_to_where_it_was_scrolled,
    test_resting_the_pointer_on_an_events_link_fetches_its_page_before_the_click,
    test_a_look_entry_is_not_fetched_ahead_as_an_events_page,
    test_a_fragment_move_on_the_no_such_page_does_not_load_the_page_again,
    test_focusing_an_events_link_fetches_its_page_before_it_is_followed,
    test_pressing_an_events_link_fetches_its_page_before_the_click_is_finished,
    test_focus_lands_on_the_events_heading_after_a_page_change_and_after_back,
    test_a_progress_bar_shows_only_once_an_events_page_has_been_waited_for_past_300_ms,
    test_the_progress_bar_animates_only_where_motion_is_not_reduced,
    test_the_events_page_is_used_by_keyboard_alone_and_focus_carries_on_from_its_heading,
    test_a_modified_or_middle_click_on_an_events_link_is_left_to_the_browser_and_the_ledger_loads_whole,
    test_an_address_the_dashboard_has_no_page_for_says_so_in_the_app_and_asks_for_no_events,
    test_the_look_links_on_an_address_with_no_page_stay_on_this_host,
    test_a_hidden_events_page_makes_no_requests_and_asks_at_once_when_shown,
    test_stopping_the_server_marks_the_events_page_not_current_and_keeps_its_figures,
    test_a_new_build_on_the_api_shows_the_updated_mark_and_freezes_the_figures,
    test_an_api_answer_the_app_cannot_decode_shows_the_updated_mark_not_broken_data,
    test_the_updated_page_reloads_when_its_tab_becomes_hidden,
    test_a_page_reloaded_once_for_an_unreadable_answer_still_reloads_for_a_new_build,
    test_a_page_still_unreadable_after_its_reload_does_not_reload_again,
    test_an_updated_page_that_cannot_store_its_reload_stays_rather_than_loop,
    test_the_updated_page_reloads_at_the_next_in_app_click,
    test_the_updated_page_reloads_after_a_few_idle_seconds,
    test_the_updated_page_never_reloads_while_the_look_menu_is_open,
    test_the_updated_page_never_reloads_while_text_is_being_typed,
    test_a_reloaded_events_page_is_drawn_at_once_with_the_list_in_the_html,
    test_polling_the_live_view_with_nothing_changed_is_answered_as_not_modified,
    test_unchanged_cards_and_rows_survive_a_refresh_that_changes_their_siblings,
    test_a_child_starting_inserts_one_running_card_and_one_finishing_removes_one,
    test_the_open_child_finishing_leaves_the_other_running_cards_in_place,
    test_the_open_childs_card_changing_keeps_its_log_scroll_and_selection,
    test_a_slot_taken_and_freed_updates_only_that_slots_card,
    test_focus_stays_on_a_log_tab_activated_by_keyboard,
    test_focus_stays_on_a_history_filter_activated_by_keyboard,
    test_focus_stays_on_a_look_entry_activated_by_keyboard,
    test_focus_moves_to_the_log_view_when_a_running_card_is_opened_by_keyboard,
    test_focus_returns_to_the_card_when_an_open_child_is_closed_by_keyboard,
    test_focus_on_the_card_shows_no_ring_after_a_mouse_close_of_a_link_reached_by_keyboard,
    test_clicking_an_open_cards_run_line_closes_it_and_clicking_it_again_reopens_it,
    test_focus_on_the_card_shows_no_ring_after_a_mouse_close_from_its_run_line_reached_by_keyboard,
    test_focus_moves_to_the_log_view_when_a_slot_card_is_activated_by_keyboard,
    test_focus_on_the_log_view_shows_no_ring_after_a_mouse_click_on_a_slot_card_reached_by_keyboard,
    test_clicking_a_slot_card_scrolls_the_running_card_to_the_top_and_focuses_the_log_view,
    test_with_reduced_motion_emulated_the_slot_card_scroll_is_instant,
    test_opening_a_child_from_its_running_card_leaves_the_scroll_position_alone,
    test_loading_the_ledger_with_a_child_open_does_not_scroll,
    test_clicking_the_slot_card_of_the_child_already_open_scrolls_its_running_card_to_the_top,
    test_clicking_the_slot_card_of_a_child_that_finished_shows_its_log_in_history,
    test_focus_moves_into_the_open_child_when_it_has_no_log_view,
    test_clicking_a_slot_card_of_a_child_with_no_log_view_focuses_the_open_child,
    test_focus_goes_to_the_look_summary_when_a_mouse_click_shuts_the_menu,
    test_focus_stays_on_the_look_menu_through_the_first_refresh,
    test_focus_stays_on_a_link_through_a_refresh_that_swaps_the_whole_page,
    test_focus_moved_during_a_clicks_fetch_is_left_alone,
    test_focus_still_moves_to_the_log_view_when_a_tick_supersedes_the_clicks_fetch,
    test_paused_updates_make_no_requests_and_do_not_tick_times,
    test_resuming_updates_restarts_refresh_log_follow_and_ticking_times,
    test_the_first_live_value_decides_for_the_server_and_the_script_alike,
    test_the_scripts_duration_wording_is_the_servers,
    test_the_older_link_loads_older_rows_in_place_and_keeps_focus_in_history,
    test_loaded_older_rows_survive_a_refresh_and_a_reload,
    test_scrolling_the_older_link_into_view_loads_older_rows_in_place,
    test_a_load_is_announced_in_a_polite_live_region,
    test_a_load_that_runs_into_the_cap_announces_the_cap,
    test_a_failed_older_fetch_is_not_retried_back_to_back,
    test_failed_refreshes_after_an_older_fetch_are_not_retried_back_to_back,
    test_older_rows_load_once_the_server_is_back,
    test_opening_a_child_runs_a_height_transition_that_ends_at_its_full_size,
    test_closing_a_child_runs_the_height_transition_back_before_its_log_view_is_removed,
    test_closing_a_child_from_its_run_line_runs_the_height_transition_back,
    test_a_refresh_with_the_child_still_open_runs_no_transition,
    test_loading_the_ledger_with_a_child_open_runs_no_transition,
    test_with_reduced_motion_emulated_opening_and_closing_run_no_transition,
    test_a_slot_taken_between_refreshes_fades_in_only_that_slots_card,
    test_a_child_starting_fades_in_its_new_running_card,
    test_a_running_cards_changing_log_does_not_fade_it,
    test_a_child_finishing_fades_in_its_new_history_row,
    test_the_only_running_child_finishing_fades_in_the_first_history_row,
    test_the_only_running_child_finishing_fades_out_its_card_before_nothing_is_running_shows,
    test_a_failed_refresh_during_a_fade_out_does_not_strand_the_part_without_its_swap,
    test_a_finished_childs_running_card_fades_out_before_it_is_removed,
    test_focus_stays_on_a_history_link_when_the_history_swaps_whole_after_a_fade,
    test_focus_moves_to_the_history_link_when_the_history_swaps_whole_after_a_fade,
    test_reduced_motion_runs_no_fade_and_changes_show_at_once,
    test_loading_the_ledger_runs_no_fade,
    test_a_page_loaded_hidden_runs_no_fade_when_first_shown,
    test_a_project_glyph_shows_its_wording_on_hover_and_on_keyboard_focus,
    test_pressing_pause_pauses_the_project_and_its_place_then_offers_resume,
    test_the_external_links_hidden_wording_changes_no_look_and_only_they_open_a_new_tab,
    test_abort_opens_its_dialog_modally_and_leaves_the_card_as_it_was,
    test_escape_and_cancel_shut_the_abort_dialog_and_return_focus_to_abort,
    test_a_timed_refresh_that_swaps_the_card_leaves_its_abort_dialog_open_with_focus_inside,
    test_submitting_the_abort_dialog_asks_for_the_abort_and_the_card_shows_the_answer,
    test_a_child_finishing_while_its_abort_dialog_is_open_takes_the_dialog_with_its_card,
    test_the_abort_buttons_name_no_html_command_and_the_script_opens_the_dialog,
    test_the_abort_glyph_is_disabled_while_katabatic_is_not_running,
]


def main():
    program = os.environ["KATABATIC_DASHBOARD"]
    failed = 0
    with sync_playwright() as playwright, tempfile.TemporaryDirectory() as scratch:
        # The nixpkgs browsers hold the full Chromium, not the separate headless shell Playwright picks by default.
        browser = playwright.chromium.launch(channel="chromium")
        for number, test in enumerate(TESTS):
            harness = Harness(browser, program, Path(scratch) / str(number))
            harness.scratch.mkdir()
            try:
                test(harness)
                print(f"ok: {test.__name__}")
            except Exception:
                failed += 1
                print(f"FAILED: {test.__name__}", file=sys.stderr)
                traceback.print_exc()
            finally:
                harness.close()
        browser.close()
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
