"""Drives the Dashboard in headless Chromium over fixture State roots.

Run with KATABATIC_DASHBOARD naming the katabatic-dashboard program and KATABATIC_DESCRIPTION
naming the fixture description. Test function names on the command line select which tests run.
"""

import collections
import contextlib
import fcntl
import io
import json
import multiprocessing
import multiprocessing.connection
import os
import random
import re
import select
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import traceback
import unittest
import unittest.mock
from datetime import datetime, timedelta, timezone
from pathlib import Path
from urllib.parse import parse_qs, urlparse

from playwright.sync_api import expect, sync_playwright

SERVE_TIMEOUT_SECONDS = 30

# The schema of src/events_database.rs as of migration 5, without migration 3's indexes. The read
# model opens the file read-only and needs only `events_v1` and `children_v2`, not the current
# user_version; `children_v1` is kept because it is still published. Keep in step with MIGRATIONS
# and VIEWS there.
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
    adopted INTEGER NOT NULL DEFAULT 0, ended_by TEXT, ci_pr_url TEXT, source TEXT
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
           stopped_on_request, outcome, note, why, recover,
           COALESCE(pr_url, ci_pr_url) AS pr_url, pr_merged_at,
           child_log, pass_logs, limit_waits, adopted, ended_by
    FROM children;
CREATE VIEW children_v2 AS
    SELECT id, number, project, kind, slot, model_account, pin, spindrift_version,
           configuration_revision, state, not_started_why, not_started_error,
           started_at, claimed_at, ended_at,
           CAST(strftime('%s', ended_at) AS INTEGER)
               - CAST(strftime('%s', started_at) AS INTEGER) AS seconds,
           issue, record_id, exit, code, signal, reason, time_limit_seconds,
           stopped_on_request, outcome, note, why, recover,
           COALESCE(pr_url, ci_pr_url) AS pr_url, pr_merged_at,
           child_log, pass_logs, limit_waits, adopted, ended_by, source
    FROM children;
PRAGMA user_version = 5;
"""


class StateRoot:
    """A fixture State root, rewritten between refreshes to take and free Slots."""

    def __init__(self, path):
        self.path = Path(path)
        self.write_status(size=2)
        self.events = sqlite3.connect(self.path / "katabatic.db", isolation_level=None)
        self.events.executescript(EVENTS_SCHEMA)

    def write_status(
        self, size, busy=(), children=(), projects=(), at="2026-01-02T03:04:05Z", removal_days=None
    ):
        """`at` is when Katabatic wrote the file. `busy` maps a Slot number to (project, child
        number). `children` are status.json Child entries, such as {"slot": 0, "project": "demo",
        "child": 1}, and `projects` its Project entries. The Live view reads a pause from
        `write_pause`, not here. With `removal_days`, the `logRemoval.days` Katabatic writes, an
        absent Child log that nothing newer than that many days names reads `pruned`."""
        slots = [
            {"slot": n, "state": "busy", "project": busy[n][0], "child": busy[n][1]}
            if n in busy
            else {"slot": n, "state": "free", "project": None, "child": None}
            for n in range(size)
        ]
        document = {
            "schema": 1,
            "at": at,
            "katabatic": {} if removal_days is None else {"logRemoval": {"days": removal_days}},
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
        """Pauses Project `name` until `ends` (a datetime) by writing its pause file, as the Dashboard and
        `katabatic pause` do. The Live view reads that file itself, so no status write is needed."""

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
    def __init__(self, browser, program, scratch, launch=None):
        self.browser = browser
        self.launch = launch
        self.extra_browsers = []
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
        """Starts the Dashboard with the Project actions on; `/` is the app's, as with them off."""
        return self.serve(state_root, self.applied_build(state_root))

    def page(self, width, reduced_motion=True, timezone_id=None, scrollbars=False):
        """A page in a fresh context. It stays visible, as the Ledger pauses refreshes while hidden.
        `timezone_id` is the browser's time zone, an IANA name; the machine's when absent. Playwright hides the
        scrollbars by default; with `scrollbars` the page is in a browser of its own that shows them."""
        browser = self.browser
        if scrollbars:
            browser = self.launch(ignore_default_args=["--hide-scrollbars"])
            self.extra_browsers.append(browser)
        context = browser.new_context(
            viewport={"width": width, "height": 700},
            reduced_motion="reduce" if reduced_motion else "no-preference",
            timezone_id=timezone_id,
        )
        self.contexts.append(context)
        return context.new_page()

    def close(self):
        # Each context keeps its renderer processes; left open, the run runs out of processes once the suite grows.
        # A close that raises after a Chromium crash must not leave the rest running into the next test, so
        # each is attempted and the first error is raised at the end.
        first = None

        def attempt(action):
            nonlocal first
            try:
                action()
            except Exception as error:
                if first is None:
                    first = error

        for context in self.contexts:
            attempt(context.close)
        for browser in self.extra_browsers:
            attempt(browser.close)
        for process in self.processes:
            attempt(process.terminate)
            attempt(process.wait)
        if first is not None:
            raise first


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

# Every address the app writes into the history, and how, so a load is seen to add no entry. A write with no
# address only keeps the scroll position in the state, as scrolling rests, and is left out.
RECORD_ADDRESS_WRITES = """() => {
    window.__writes = [];
    for (const method of ['pushState', 'replaceState']) {
        const original = history[method].bind(history);
        history[method] = (state, title, href) => {
            if (href != null) window.__writes.push([method, String(href)]);
            return original(state, title, href);
        };
    }
}"""


def test_the_apps_ledger_loads_older_history_as_the_end_nears_the_view(harness):
    root = harness.state_root("ledger-older")
    seeded_history(root, 8)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 200})
    page.goto(url + "/?size=3")
    history_section = page.locator('section[data-part="history"]')
    expect(history_section.locator("li")).to_have_count(3)
    assert page.evaluate(HISTORY_TIMES) == [
        "2026-01-01T08:30:00Z", "2026-01-01T07:30:00Z", "2026-01-01T06:30:00Z",
    ]
    expect(history_section.locator("a[data-older]")).to_have_count(0)
    expect(history_section).not_to_contain_text("No older Child.")
    page.evaluate("window.__marker = 'same document'")
    page.evaluate(RECORD_ADDRESS_WRITES)
    entries = page.evaluate("history.length")

    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    expect(history_section.locator("li")).to_have_count(8)
    expect(history_section).to_contain_text("No older Child.")
    assert len(page.evaluate(HISTORY_TIMES)) == 8
    assert page.evaluate(HISTORY_TIMES)[-1] == "2026-01-01T01:30:00Z"
    expect(page).to_have_url(url + f"/?size=3&through={child_id(1)}")
    assert page.evaluate("window.__writes") == [
        ["replaceState", f"{url}/?size=3&through={child_id(3)}"],
        ["replaceState", f"{url}/?size=3&through={child_id(1)}"],
    ], page.evaluate("window.__writes")
    assert page.evaluate("history.length") == entries, "a load added a history entry"
    assert page.evaluate("window.__marker") == "same document", "the page was loaded again"

    page.reload()
    expect(history_section.locator("li")).to_have_count(8)
    expect(history_section).to_contain_text("No older Child.")

    page.evaluate("window.__marker = 'same document'")
    history_section.get_by_role("link", name="All events").click()
    expect(page).to_have_url(url + "/events")
    page.go_back()
    expect(page).to_have_url(url + f"/?size=3&through={child_id(1)}")
    expect(history_section.locator("li")).to_have_count(8)
    page.go_forward()
    expect(page).to_have_url(url + "/events")
    page.go_back()
    expect(history_section.locator("li")).to_have_count(8)
    expect(history_section).to_contain_text("No older Child.")
    assert page.evaluate("window.__marker") == "same document", "the page was loaded again"


def linked_history(harness, name, count):
    """`count` ended Children, each naming a Child log file, so every row has a link to tab to; the logs hold
    `line of <number>`."""
    root = harness.state_root(name)
    seeded_history(root, count)
    for number in range(1, count + 1):
        log = root.write_log(f"finished-{number}.log", f"line of {number}\n")
        root.end_child(child_id(number), child_log=str(log))
    return root


def record_history_asks(page):
    """The History asks the page makes, as (seconds, address) in order."""
    asks = []
    page.on(
        "request",
        lambda request: "/api/v0/history" in request.url
        and asks.append((time.monotonic(), request.url)),
    )
    return asks


def older_asks(asks):
    return [url for _, url in asks if re.search(r"[?&](before|through)=", url)]


def seeded_history_root(harness, name, count):
    root = harness.state_root(name)
    seeded_history(root, count)
    return root


def test_tabbing_to_the_last_row_loads_older_rows_and_focus_stays_on_that_row(harness):
    root = linked_history(harness, "ledger-older-focus", 8)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 200})
    page.goto(url + "/?size=3")
    history_section = page.locator('section[data-part="history"]')
    expect(history_section.locator("li")).to_have_count(3)
    links = history_section.locator("a[data-open]")
    expect(links.nth(2)).to_have_attribute("href", re.compile(f"open={child_id(6)}$"))

    links.nth(1).focus()
    page.keyboard.press("Tab")
    expect(history_section.locator("li")).to_have_count(8)
    focused = "[document.activeElement.localName, document.activeElement.getAttribute('href')]"
    name, href = page.evaluate(focused)
    assert name == "a" and href.endswith(f"open={child_id(6)}"), (name, href)

    page.keyboard.press("Tab")
    name, href = page.evaluate(focused)
    assert name == "a" and href.endswith(f"open={child_id(5)}"), (name, href)


def test_loaded_rows_survive_a_live_update_and_a_new_child_joins_at_the_top(harness):
    root = seeded_history_root(harness, "ledger-older-live", 8)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 200})
    page.goto(url + "/?size=3")
    history_section = page.locator('section[data-part="history"]')
    expect(history_section.locator("li")).to_have_count(3)
    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    expect(history_section.locator("li")).to_have_count(8)
    expect(history_section).to_contain_text("No older Child.")
    page.evaluate("window.__marker = 'same document'")

    root.insert_child(
        id=child_id(9), number=9, project="demo", kind="issue", slot=0, state="ended",
        started_at="2026-01-01T09:00:00Z", ended_at="2026-01-01T09:30:00Z", outcome="complete",
    )
    expect(history_section.locator("li")).to_have_count(9, timeout=10_000)
    times = page.evaluate(HISTORY_TIMES)
    assert times[0] == "2026-01-01T09:30:00Z", times
    assert times[-1] == "2026-01-01T01:30:00Z", times
    expect(history_section).to_contain_text("No older Child.")
    expect(page).to_have_url(url + f"/?size=3&through={child_id(1)}")
    assert page.evaluate("window.__marker") == "same document", "the page was loaded again"


def test_an_open_child_among_the_history_rows_stays_open_as_more_load(harness):
    root = linked_history(harness, "ledger-older-open", 8)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 200})
    page.goto(url + "/?size=3")
    history_section = page.locator('section[data-part="history"]')
    expect(history_section.locator("ul > li[data-tone]")).to_have_count(3)

    history_section.locator("a[data-open]").nth(1).click()
    shown = history_section.locator("li.open section[data-part='open-child']")
    expect(shown.locator("pre[data-log]")).to_contain_text("line of 7")
    page.evaluate("window.__marker = 'same document'")

    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    expect(history_section.locator("ul > li[data-tone]")).to_have_count(8)
    expect(history_section).to_contain_text("No older Child.")
    expect(history_section.locator("li.open")).to_have_count(1)
    expect(shown.locator("pre[data-log]")).to_contain_text("line of 7")
    assert page.evaluate("window.__marker") == "same document", "the page was loaded again"
    query = parse_qs(urlparse(page.url).query)
    assert query == {"size": ["3"], "open": [child_id(7)], "through": [child_id(1)]}, page.url

    page.wait_for_timeout(2500)
    expect(history_section.locator("li.open")).to_have_count(1)
    expect(shown.locator("pre[data-log]")).to_contain_text("line of 7")


def test_a_history_load_that_fails_is_tried_again_after_a_poll_period_not_at_once(harness):
    root = seeded_history_root(harness, "ledger-older-retry", 8)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 200})
    failed = []

    def refuse_the_first_older_ask(route):
        if not failed:
            failed.append(time.monotonic())
            route.abort()
        else:
            route.continue_()

    page.route(re.compile(r"/api/v0/history\?.*before="), refuse_the_first_older_ask)
    asks = record_history_asks(page)
    page.goto(url + "/?size=3")
    history_section = page.locator('section[data-part="history"]')
    expect(history_section.locator("li")).to_have_count(3)

    region = page.locator('[aria-live="polite"]')
    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    page.wait_for_timeout(500)
    assert failed, "the first older ask was not refused"
    expect(region).to_have_text("")
    expect(history_section.locator("li")).to_have_count(8, timeout=10_000)
    expect(history_section).to_contain_text("No older Child.")
    expect(region).to_have_text("Loaded 2 older Children. No older Child.")

    before = [(at, ask) for at, ask in asks if "before=" in ask]
    assert before[0][1] == before[1][1], before
    gap = before[1][0] - before[0][0]
    assert 0.9 <= gap < 4, f"the retry came {gap:.2f}s after the failed ask"
    assert older_asks(asks)[:2] == [before[0][1], before[1][1]], older_asks(asks)


def test_the_end_of_history_says_no_older_child_and_asks_no_more(harness):
    root = seeded_history_root(harness, "ledger-older-end", 8)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 200})
    asks = record_history_asks(page)
    page.goto(url + "/?size=3")
    history_section = page.locator('section[data-part="history"]')
    expect(history_section.locator("li")).to_have_count(3)
    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    expect(history_section.locator("li")).to_have_count(8)
    expect(history_section).to_contain_text("No older Child.")

    settled = len(older_asks(asks))
    page.evaluate("scrollTo(0, 0)")
    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    page.wait_for_timeout(2500)
    assert len(older_asks(asks)) == settled, older_asks(asks)[settled:]
    expect(history_section.locator("li")).to_have_count(8)


def test_an_older_history_load_is_announced_politely_outside_the_app(harness):
    # (Children seeded, page size, rows on show after the first load, what is said). The last load is far enough from
    # the end that the next one does not follow at once, so only the count is said.
    for name, count, size, rows, said in (
        ("ledger-older-announce-one", 4, 3, 4, "Loaded 1 older Child. No older Child."),
        ("ledger-older-announce-many", 6, 3, 6, "Loaded 3 older Children. No older Child."),
        ("ledger-older-announce-more", 60, 15, 30, "Loaded 15 older Children."),
    ):
        root = seeded_history_root(harness, name, count)
        url = harness.serve(root)
        page = harness.page(width=800)
        page.set_viewport_size({"width": 800, "height": 200})
        page.goto(url + f"/?size={size}")
        history_section = page.locator('section[data-part="history"]')
        expect(history_section.locator("li")).to_have_count(size)
        region = page.locator('[aria-live="polite"]')
        expect(region).to_have_count(1)
        expect(region).to_have_text("")
        assert region.evaluate("el => el.parentElement === document.body && !el.closest('#app')")

        page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
        expect(history_section.locator("li")).to_have_count(rows)
        expect(region).to_have_text(said)
        expect(region).to_have_class("visually-hidden")
        page.wait_for_timeout(500)
        expect(history_section.locator("li")).to_have_count(rows)
        expect(region).to_have_text(said)


def test_the_announcing_region_survives_a_live_update_and_a_move_between_pages(harness):
    root = seeded_history_root(harness, "ledger-older-announce-survives", 40)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 200})
    page.goto(url + "/?size=15")
    history_section = page.locator('section[data-part="history"]')
    expect(history_section.locator("li")).to_have_count(15)
    region = page.locator('[aria-live="polite"]')
    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    expect(history_section.locator("li")).to_have_count(30)
    expect(region).to_have_text("Loaded 15 older Children.")
    page.evaluate("document.querySelector('[aria-live=\"polite\"]').__same = true")

    def the_same_region(where):
        expect(region).to_have_count(1)
        assert region.evaluate(
            "el => el.__same === true && el.parentElement === document.body && !el.closest('#app')"
        ), f"the region is not the same node on body after {where}"

    root.insert_child(
        id=child_id(41), number=41, project="demo", kind="issue", slot=0, state="ended",
        started_at="2026-01-03T09:00:00Z", ended_at="2026-01-03T09:30:00Z", outcome="complete",
    )
    expect(history_section.locator("li")).to_have_count(31, timeout=10_000)
    the_same_region("a live update")

    page.locator("header nav").get_by_role("link", name="Projects", exact=True).click()
    page.wait_for_url(url + "/projects")
    the_same_region("moving to Projects")
    page.go_back()
    expect(page).to_have_url(re.compile(r"/\?size=15"))
    history_section = page.locator('section[data-part="history"]')
    expect(history_section.locator("li").first).to_be_visible()
    the_same_region("moving back to the Ledger")

    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    expect(region).to_have_text("Loaded 10 older Children. No older Child.")
    the_same_region("a further load")


def test_a_history_that_reaches_its_cap_says_so_and_asks_no_more(harness):
    root = seeded_history_root(harness, "ledger-older-cap", 1001)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 200})
    asks = record_history_asks(page)
    page.goto(url + "/?size=1000")
    history_section = page.locator('section[data-part="history"]')
    expect(history_section.locator("li")).to_have_count(1000, timeout=20_000)
    expect(history_section.locator("p[data-capped]")).to_have_count(0)
    # One Child is behind the first page, so its load is the one that reaches the cap. That load answers and redraws
    # all 1000 rows, which outlasts the default wait on a loaded runner.
    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    expect(history_section.locator("p[data-capped]")).to_have_text(
        "History shows at most 1000 Children at once.", timeout=20_000
    )
    expect(history_section).not_to_contain_text("No older Child.")
    # The first page already holds the cap, so nothing is added: the cap is all there is to say.
    expect(page.locator('[aria-live="polite"]')).to_have_text("History shows at most 1000 Children at once.")

    settled = len(older_asks(asks))
    page.evaluate("scrollTo(0, 0)")
    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    page.wait_for_timeout(2500)
    assert len(older_asks(asks)) == settled, older_asks(asks)[settled:]
    expect(history_section.locator("li")).to_have_count(1000)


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
    link = card.locator('a[aria-label="Open Child log"]')
    expect(link).to_have_attribute("href", "/?open=demo-1")

    line, peeked = card.locator(".run-line").bounding_box(), peek.bounding_box()
    # Where the card is hit: the line opens the Child's log, the peek under it is not a link.
    on_line = card.locator(".run-line").evaluate(
        "el => document.elementFromPoint(el.getBoundingClientRect().left + 2,"
        " el.getBoundingClientRect().top + 2).closest('a')?.getAttribute('href')"
    )
    on_peek = peek.evaluate(
        "el => document.elementFromPoint(el.getBoundingClientRect().left + 2,"
        " el.getBoundingClientRect().top + 2).closest('a')"
    )
    assert on_line == "/?open=demo-1", on_line
    assert on_peek is None, "the peek is inside the link"
    assert line["y"] + line["height"] <= peeked["y"] + 1, (line, peeked)


def test_an_open_running_card_hides_its_peek_while_its_logs_are_shown_and_the_peek_returns_after_they_fold_up(harness):
    root = harness.state_root("ledger-peek-while-open")
    busy, running = {}, []
    for slot in (0, 1):
        number = slot + 1
        log = root.write_log(f"demo-{number}.log", "".join(f"line {n}\n" for n in range(40)) + f"peeked {number}\n")
        root.insert_child(
            id=f"demo-{number}", number=number, project="demo", kind="issue", slot=slot, state="running",
            started_at=f"2026-01-02T03:0{slot}:00Z", child_log=str(log),
        )
        busy[slot] = ("demo", number)
        running.append({"slot": slot, "project": "demo", "child": number, "started": f"2026-01-02T03:0{slot}:00Z"})
    root.write_status(size=2, busy=busy, children=running)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    # The open logs hold list items of their own, so the cards are the items that carry a colour.
    cards = page.locator('section[data-part="running"] li[data-colour]')
    expect(cards).to_have_count(2)
    first, second = cards.nth(0), cards.nth(1)
    expect(first.locator("pre.peek")).to_contain_text("peeked 1")
    expect(second.locator("pre.peek")).to_contain_text("peeked 2")

    first.locator('a[aria-label="Open Child log"]').click()
    expect(first.locator('section[data-part="open-child"] pre[data-log]')).to_contain_text("peeked 1")
    settled(page, STYLE_GONE)
    expect(first.locator("pre.peek")).to_have_count(1)
    expect(first.locator("pre.peek")).to_be_hidden()
    expect(first.locator("pre.peek")).to_have_attribute("hidden", "")
    # Hidden, the peek is out of the accessibility tree, so the lines are read once: in the logs.
    assert first.aria_snapshot().count("peeked 1") == 1, first.aria_snapshot()
    expect(second.locator("pre.peek")).to_contain_text("peeked 2")
    expect(second.locator("pre.peek")).to_be_visible()

    # Switching: the second card loses its peek as the first card gets its back.
    second.locator('a[aria-label="Open Child log"]').click()
    expect(second.locator('section[data-part="open-child"] pre[data-log]')).to_contain_text("peeked 2")
    expect(first.locator('section[data-part="open-child"]')).to_have_count(0)
    settled(page, STYLE_GONE)
    expect(second.locator("pre.peek")).to_have_count(1)
    expect(second.locator("pre.peek")).to_be_hidden()
    expect(first.locator("pre.peek")).to_contain_text("peeked 1")
    expect(first.locator("pre.peek")).to_be_visible()

    # Closing: the peek waits for the logs to fold up, so at no frame are both drawn.
    page.evaluate(
        """() => {
      window.samples = [];
      window.sampling = true;
      const card = document.querySelectorAll('section[data-part="running"] li[data-colour]')[1];
      const sample = () => {
        const logs = card.querySelector('section[data-part="open-child"]');
        const peek = card.querySelector('pre.peek');
        window.samples.push({
          logs: logs !== null,
          folding: logs !== null && logs.hasAttribute('style'),
          peek: peek !== null && getComputedStyle(peek).display !== 'none',
        });
        if (window.sampling) requestAnimationFrame(sample);
      };
      sample();
    }"""
    )
    second.locator('section[data-part="open-child"] a.close').click()
    expect(second.locator('section[data-part="open-child"]')).to_have_count(0)
    expect(second.locator("pre.peek")).to_be_visible()
    expect(second.locator("pre.peek")).to_contain_text("peeked 2")
    page.wait_for_timeout(200)
    frames = page.evaluate("window.sampling = false, window.samples")
    # A mid-fold frame with no peek ties the peek's return to the shade, not just to the click.
    assert any(f["folding"] and not f["peek"] for f in frames), frames
    assert any(not f["logs"] and f["peek"] for f in frames), frames
    assert all(f["logs"] != f["peek"] for f in frames), frames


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


# A Child the abort request can name: the Dashboard takes only an identity of this shape.
CHILD = "01968a3c-0000-7000-8000-000000000001"


def abortable_running_child(harness, name, text="first line\n"):
    """A Running card whose Abort is offered: actions on, and the State root's lock held, as Katabatic
    holds it. Returns (root, log, url, lock); the lock lasts as long as `lock` is open."""
    root = harness.state_root(name)
    description = harness.applied_build(root)
    log = root.write_log("demo-1.log", text)
    root.insert_child(
        id=CHILD, number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T01:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z"}
    root.write_status(size=1, busy={0: ("demo", 1)}, children=[running])
    return root, log, harness.serve(root, description), running_katabatic(root)


def abort_posts(page):
    """The POSTs to the abort endpoint the page has made so far, as a list that grows."""
    posts = []
    page.on("request", lambda request: posts.append(request) if request.method == "POST" and request.url.endswith("/api/v0/abort") else None)
    return posts


def test_abort_opens_its_dialog_modally_and_sends_nothing_until_confirmed(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-opens")
    page = harness.page(width=800)
    posts = abort_posts(page)
    page.goto(url + "/")
    page.evaluate("window.__marker = 'same document'")
    card = page.locator('section[data-part="running"] li')
    dialog = card.locator("dialog")
    abort = card.get_by_role("button", name="Abort", exact=True)
    expect(dialog).to_have_count(1)
    assert not dialog.evaluate("(d) => d.matches(':modal')")
    before = page.url
    abort.click()
    expect(dialog).to_be_visible()
    assert dialog.evaluate("(d) => d.matches(':modal')"), "not modal"
    expect(dialog.get_by_role("button", name="Abort this Child")).to_be_focused()
    assert page.url == before, page.url
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"
    page.wait_for_timeout(300)
    assert posts == [], "the first step sent a request"
    lock.close()


def test_escape_and_cancel_shut_the_abort_dialog_and_return_focus_to_abort(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-closes")
    page = harness.page(width=800)
    posts = abort_posts(page)
    card = page.locator('section[data-part="running"] li')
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
    page.wait_for_timeout(300)
    assert posts == [], "shutting the dialog sent a request"
    lock.close()


def test_a_timed_refresh_that_changes_the_card_leaves_its_abort_dialog_open_with_focus_inside(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-refresh")
    page = harness.page(width=800)
    page.clock.install()
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li')
    dialog = card.locator("dialog")
    peek = card.locator("pre.peek")
    abort = card.get_by_role("button", name="Abort", exact=True)
    expect(peek).to_contain_text("first line")
    abort.click()
    expect(dialog).to_be_visible()
    submit = dialog.get_by_role("button", name="Abort this Child")
    expect(submit).to_be_focused()
    page.evaluate("document.querySelector('dialog').kept = true")

    with log.open("a") as appended:
        appended.write("second line\n")
    page.clock.run_for(11_000)
    expect(peek).to_contain_text("second line")

    assert page.evaluate("document.querySelector('dialog').kept === true"), "the dialog was replaced"
    assert dialog.evaluate("(d) => d.open && d.matches(':modal')"), "the dialog was shut or lost its modality"
    expect(submit).to_be_focused()
    page.keyboard.press("Escape")
    expect(dialog).to_be_hidden()
    expect(abort).to_be_focused()
    lock.close()


def test_a_child_finishing_while_its_abort_dialog_is_open_takes_the_dialog_with_its_card(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-finished")
    page = harness.page(width=800)
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.clock.install()
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li')
    card.get_by_role("button", name="Abort", exact=True).click()
    expect(card.locator("dialog")).to_be_visible()

    root.end_child(CHILD, state="ended", ended_at="2026-01-02T01:30:00Z", outcome="complete")
    root.write_status(size=1)
    page.clock.run_for(11_000)
    expect(card).to_have_count(0)
    assert page.locator("dialog").count() == 0
    assert errors == [], errors
    lock.close()


def test_the_abort_glyph_names_no_html_command_and_the_script_opens_the_dialog(harness):
    # Safari before 26.2 ignores commandfor, so a button using it would do nothing there.
    root, log, url, lock = abortable_running_child(harness, "abort-no-command")
    page = harness.page(width=800)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li')
    expect(card.get_by_role("button", name="Abort", exact=True)).to_have_count(1)
    assert card.locator("[commandfor], [command]").count() == 0, card.inner_html()
    lock.close()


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
    card = page.locator('section[data-part="running"] li')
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
    lock.close()


def test_abort_is_reached_opened_and_confirmed_by_keyboard_and_sends_one_request(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-keyboard")
    page = harness.page(width=800)
    posts = abort_posts(page)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li')
    dialog = card.locator("dialog")
    abort = card.get_by_role("button", name="Abort", exact=True)
    submit = dialog.get_by_role("button", name="Abort this Child")
    mark = card.get_by_role("status")
    expect(abort).to_be_visible()
    expect(mark).to_have_text("")

    for _ in range(60):
        page.keyboard.press("Tab")
        if abort.evaluate("(button) => button === document.activeElement"):
            break
    expect(abort).to_be_focused()
    for key in ("Space", "Enter"):
        page.keyboard.press(key)
        expect(dialog).to_be_visible()
        expect(submit).to_be_focused()
        assert posts == [], "opening the dialog sent a request"
        page.keyboard.press("Escape")
        expect(abort).to_be_focused()
    page.keyboard.press("Enter")
    expect(submit).to_be_focused()
    page.keyboard.press("Enter")
    expect(dialog).to_be_hidden()
    expect(mark).to_have_text(re.compile(rf"Child {CHILD}"))
    expect(abort).to_be_focused()
    page.wait_for_timeout(300)
    assert len(posts) == 1, posts
    assert posts[0].post_data_json == {"child": CHILD}, posts[0].post_data
    lock.close()


def test_an_abort_confirmed_while_katabatic_is_not_running_says_so_in_the_cards_mark(harness):
    # The app is not told whether Katabatic runs, so Abort stays offered and the answer says it is not running.
    root, log, url, lock = abortable_running_child(harness, "abort-not-running")
    lock.close()
    page = harness.page(width=800)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li')
    abort = card.get_by_role("button", name="Abort", exact=True)
    abort.click()
    card.get_by_role("button", name="Abort this Child").click()
    mark = card.get_by_role("status")
    expect(mark).to_have_text(
        f"Could not ask Katabatic to abort Child {CHILD}. Katabatic is not running, so nothing can be asked of it."
    )
    expect(mark).to_have_attribute("data-tone", "failure")
    expect(card.locator("dialog")).to_be_hidden()
    expect(abort).not_to_have_attribute("aria-disabled", "true")


def test_a_pending_abort_leaves_its_glyph_in_place_but_unavailable_and_asks_once(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-pending")
    page = harness.page(width=800)
    posts = abort_posts(page)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li')
    dialog = card.locator("dialog")
    abort = card.get_by_role("button", name="Abort", exact=True)
    mark = card.get_by_role("status")
    abort.click()
    card.get_by_role("button", name="Abort this Child").click()
    expect(mark).to_have_text(re.compile(r"Waiting for Katabatic to take it up"))
    expect(abort).to_have_attribute("aria-disabled", "true")
    abort.click(force=True)
    assert not dialog.evaluate("(d) => d.open"), "a pending abort offered a second one"
    page.wait_for_timeout(300)
    assert len(posts) == 1, posts
    lock.close()


def confirm_abort(page, card):
    """Opens the card's Abort dialog and confirms it; returns the response to the POST."""
    card.get_by_role("button", name="Abort", exact=True).click()
    with page.expect_response("**/api/v0/abort") as sent:
        card.get_by_role("button", name="Abort this Child").click()
    return sent.value


def test_a_confirmed_abort_shows_pending_at_once_and_aborting_only_once_katabatic_took_it_up(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-lifecycle")
    page = harness.page(width=800)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li')
    mark = card.get_by_role("status")
    abort = card.get_by_role("button", name="Abort", exact=True)
    expect(mark).to_have_text("")

    sent = confirm_abort(page, card)
    expect(mark).to_have_text(f"Request to abort Child {CHILD} written. Waiting for Katabatic to take it up.")
    assert "Aborting" not in card.inner_text(), card.inner_text()
    expect(abort).to_have_attribute("aria-disabled", "true")
    page.wait_for_timeout(1_500)
    expect(mark).to_have_text(re.compile(r"Waiting for Katabatic"))
    assert "Aborting" not in card.inner_text(), card.inner_text()

    answer_request(root, sent.json()["id"], "request-accepted", kind="abort", target=CHILD)
    expect(mark).to_have_text(f"Aborting Child {CHILD}: Katabatic took up the request to abort it.", timeout=5_000)
    expect(card).to_have_count(1)
    lock.close()


def test_a_refused_abort_shows_katabatics_reason_in_the_cards_mark_and_the_card_is_not_aborting(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-refused")
    page = harness.page(width=800)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li')
    mark = card.get_by_role("status")
    sent = confirm_abort(page, card)
    expect(mark).to_have_text(re.compile(r"Waiting for Katabatic"))

    answer_request(root, sent.json()["id"], "request-refused", kind="abort", target=CHILD, reason="no-such-child")
    expect(mark).to_have_text(
        f"Katabatic refused the request to abort Child {CHILD}. No running Child has that identity: it has ended or never ran.",
        timeout=5_000,
    )
    expect(mark).to_have_attribute("data-tone", "warning")
    assert "Aborting" not in card.inner_text(), card.inner_text()
    expect(card.get_by_role("button", name="Abort", exact=True)).not_to_have_attribute("aria-disabled", "true")
    lock.close()


def test_an_abort_katabatic_does_not_take_up_within_the_requests_max_age_goes_stale(harness):
    root = harness.state_root("abort-stale")
    description = harness.applied_build(root, request_max_age=3)
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id=CHILD, number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T01:00:00Z", child_log=str(log),
    )
    root.write_status(size=1, busy={0: ("demo", 1)}, children=[{"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z"}])
    lock = running_katabatic(root)
    page = harness.page(width=800)
    page.goto(harness.serve(root, description) + "/")
    card = page.locator('section[data-part="running"] li')
    mark = card.get_by_role("status")
    confirm_abort(page, card)
    expect(mark).to_have_text(re.compile(r"Waiting for Katabatic"))
    expect(mark).to_have_text(
        f"Katabatic did not answer the request to abort Child {CHILD} in time. It may not be running; try again.",
        timeout=8_000,
    )
    assert "Aborting" not in card.inner_text(), card.inner_text()
    expect(card.get_by_role("button", name="Abort", exact=True)).not_to_have_attribute("aria-disabled", "true")
    lock.close()


def test_an_abort_from_a_stale_page_shows_its_reason_in_the_cards_mark(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-stale-page")
    page = harness.page(width=800)
    page.route(
        "**/api/v0/abort",
        lambda route: route.continue_(headers={**route.request.headers, "x-katabatic-token": "not-this-pages"}),
    )
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li')
    mark = card.get_by_role("status")
    sent = confirm_abort(page, card)
    assert sent.status == 403, sent.status
    expect(mark).to_have_text(f"Could not ask Katabatic to abort Child {CHILD}. This page is out of date. Reload it and try again.")
    expect(mark).to_have_attribute("data-tone", "failure")
    assert "Aborting" not in card.inner_text(), card.inner_text()
    expect(card.locator("dialog")).to_be_hidden()
    lock.close()


def test_the_cards_abort_marks_are_announced_as_a_status_in_the_accessibility_snapshot(harness):
    root, log, url, lock = abortable_running_child(harness, "abort-announced")
    page = harness.page(width=800)
    page.goto(url + "/")
    card = page.locator('section[data-part="running"] li')
    mark = card.get_by_role("status")
    assert "- status" in card.aria_snapshot(), card.aria_snapshot()
    release = hold_answers(page, "**/api/v0/abort")
    card.get_by_role("button", name="Abort", exact=True).click()
    card.get_by_role("button", name="Abort this Child").click()
    expect(mark).to_have_text(f"Asking Katabatic to abort Child {CHILD}.")
    snapshot = card.aria_snapshot()
    assert f"- status: Asking Katabatic to abort Child {CHILD}." in snapshot, snapshot
    release()
    expect(mark).to_have_text(re.compile(r"Waiting for Katabatic"))
    snapshot = card.aria_snapshot()
    assert f"- status: Request to abort Child {CHILD} written. Waiting for Katabatic to take it up." in snapshot, snapshot
    assert 'button "Abort" [disabled]' in snapshot, snapshot
    lock.close()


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

    page.locator('section[data-part="running"] a[aria-label="Open Child log"]').click()
    page.wait_for_url(url + "/?open=demo-1")
    expect(page.locator('section[data-part="running"] section[data-part="open-child"]')).to_be_visible()
    stayed("a Running card")
    page.go_back()
    on_the_ledger("Back from a Running card's open log")

    page.locator('section[data-part="slots"] li a[href="/?open=demo-1"]').click()
    page.wait_for_url(url + "/?open=demo-1")
    expect(page.locator('section[data-part="running"] section[data-part="open-child"]')).to_be_visible()
    stayed("a Slot")
    page.go_back()
    on_the_ledger("Back from a Slot's open log")

    page.locator(f'section[data-part="history"] a[data-open][href="/?open={child_id(2)}"]').first.click()
    page.wait_for_url(url + f"/?open={child_id(2)}")
    expect(page.locator('section[data-part="history"] li.open section[data-part="open-child"]')).to_be_visible()
    stayed("a History row")
    page.go_back()
    on_the_ledger("Back from a History row's open log")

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


def open_log_fixture(harness, name, text="first line\n"):
    root = harness.state_root(name)
    log = root.write_log("demo-1.log", text)
    running_child(root, child_log=str(log))
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    return root, log


def test_clicking_a_running_card_opens_its_logs_beneath_it_without_a_page_load_and_the_address_shows_open(harness):
    root, _ = open_log_fixture(harness, "ledger-open")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/")
    expect(page.locator('section[data-part="open-child"]')).to_have_count(0)
    page.evaluate("window.__marker = 'same document'")

    page.locator('section[data-part="running"] a[aria-label="Open Child log"]').click()
    page.wait_for_url(url + "/?open=demo-1")
    # The log's Panel is drawn inside the card's own `li`, under its line.
    shown = page.locator('section[data-part="running"] li section[data-part="open-child"]')
    expect(shown).to_have_count(1)
    expect(shown.locator("pre[data-log]")).to_contain_text("first line")
    expect(shown.locator("a.close")).to_be_visible()
    assert page.evaluate("window.__marker") == "same document", "opening the log loaded the page again"


def test_opening_from_a_running_card_leaves_the_scroll_where_it_was(harness):
    root, _ = open_log_fixture(harness, "ledger-open-scroll")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 200})
    page.goto(url + "/")
    link = page.locator('section[data-part="running"] a[aria-label="Open Child log"]')
    expect(link).to_be_visible()
    page.evaluate("window.__marker = 'same document'")
    # Playwright scrolls a target out of view into it before clicking; the card has to be in view already.
    page.evaluate("scrollTo(0, scrollY + document.querySelector('section[data-part=\"running\"] a[aria-label=\"Open Child log\"]').getBoundingClientRect().top - 60)")
    left_at = page.evaluate("scrollY")
    assert left_at > 0, left_at

    link.click()
    page.wait_for_url(url + "/?open=demo-1")
    expect(page.locator('section[data-part="open-child"] pre[data-log]')).to_contain_text("first line")
    page.wait_for_timeout(200)
    assert page.evaluate("scrollY") == left_at, page.evaluate("scrollY")
    assert page.evaluate("window.__marker") == "same document", "opening the log loaded the page again"


OPEN_CARD_TOP = "document.querySelector('section[data-part=\"open-child\"]').closest('li').getBoundingClientRect().top"


def test_clicking_a_slot_card_scrolls_its_running_card_into_view_and_focuses_the_logs(harness):
    root, _ = open_log_fixture(harness, "slot-click-scroll", "first line\n" * 40)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.set_viewport_size({"width": 800, "height": 200})
    page.goto(url + "/")
    link = page.locator('section[data-part="slots"] a[href]')
    expect(link).to_be_visible()
    page.evaluate("window.__marker = 'same document'")
    page.evaluate("window.__scrolls = []; addEventListener('scroll', () => window.__scrolls.push(scrollY))")

    link.click()
    page.wait_for_url(url + "/?open=demo-1")
    logs = page.locator('section[data-part="running"] li section[data-part="open-child"]')
    expect(logs.locator("pre[data-log]")).to_contain_text("first line")
    # The glide settles with the Running card's top, not its logs Panel's, at the window's top.
    for _ in range(50):
        if abs(page.evaluate(OPEN_CARD_TOP)) < 5:
            break
        page.wait_for_timeout(100)
    assert abs(page.evaluate(OPEN_CARD_TOP)) < 5, page.evaluate(OPEN_CARD_TOP)
    focused = page.evaluate("document.activeElement.matches('section[data-part=\"open-child\"] pre[data-log]')")
    assert focused, page.evaluate("document.activeElement.outerHTML.slice(0, 100)")
    # A glide passes through places between where it began and where it ends.
    assert len(set(page.evaluate("window.__scrolls"))) > 2, page.evaluate("window.__scrolls")
    assert page.evaluate("window.__marker") == "same document", "opening the log loaded the page again"


def test_a_slot_cards_pending_scroll_is_abandoned_when_the_reader_scrolls_before_the_logs_are_drawn(harness):
    root, _ = open_log_fixture(harness, "slot-click-abandoned", "first line\n" * 40)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.set_viewport_size({"width": 800, "height": 200})
    page.goto(url + "/")
    link = page.locator('section[data-part="slots"] a[href]')
    expect(link).to_be_visible()
    held = []
    page.route("**/api/v0/children/*", lambda route: held.append(route))

    link.click()
    page.wait_for_url(url + "/?open=demo-1")
    wait_for_held(page, held, 1)
    page.mouse.wheel(0, 40)
    page.wait_for_timeout(200)
    left_at = page.evaluate("scrollY")
    for route in held:
        route.continue_()
    page.unroute("**/api/v0/children/*")
    expect(page.locator('section[data-part="open-child"] pre[data-log]')).to_contain_text("first line")
    page.wait_for_timeout(500)
    assert page.evaluate("scrollY") == left_at, (left_at, page.evaluate("scrollY"))
    focused = page.evaluate("document.activeElement.matches('section[data-part=\"open-child\"] pre[data-log]')")
    assert not focused, "the late answer pulled focus to the logs"


def test_with_reduced_motion_a_slot_cards_scroll_is_instant(harness):
    root, _ = open_log_fixture(harness, "slot-click-instant", "first line\n" * 40)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=True)
    page.set_viewport_size({"width": 800, "height": 200})
    page.goto(url + "/")
    link = page.locator('section[data-part="slots"] a[href]')
    expect(link).to_be_visible()
    # Playwright scrolls a target out of view into it before clicking, which would be a scroll of its own.
    link.scroll_into_view_if_needed()
    page.wait_for_timeout(200)
    page.evaluate("window.__scrolls = []; addEventListener('scroll', () => window.__scrolls.push(scrollY))")

    link.click()
    page.wait_for_url(url + "/?open=demo-1")
    expect(page.locator('section[data-part="open-child"] pre[data-log]')).to_be_focused()
    page.wait_for_timeout(1000)
    # One jump: the only position the page was ever seen at is where it landed.
    scrolls = page.evaluate("window.__scrolls")
    assert len(set(scrolls)) == 1 and scrolls[0] > 0, scrolls
    card_top = page.evaluate(OPEN_CARD_TOP)
    assert abs(card_top) < 5, card_top


def test_loading_the_ledger_with_a_child_open_does_not_scroll(harness):
    root, _ = open_log_fixture(harness, "ledger-open-load-scroll", "first line\n" * 40)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.set_viewport_size({"width": 800, "height": 200})
    page.add_init_script("window.__scrolls = []; addEventListener('scroll', () => window.__scrolls.push(scrollY))")
    page.goto(url + "/?open=demo-1")
    expect(page.locator('section[data-part="open-child"] pre[data-log]')).to_contain_text("first line")
    page.wait_for_timeout(1000)
    assert page.evaluate("scrollY") == 0, page.evaluate("scrollY")
    assert page.evaluate("window.__scrolls") == [], page.evaluate("window.__scrolls")
    assert not page.evaluate("document.activeElement.matches('pre[data-log]')"), "the open logs took focus on load"


def test_the_open_log_on_the_ledger_grows_as_its_file_does(harness):
    root, log = open_log_fixture(harness, "ledger-open-follow")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/?open=demo-1")
    page.evaluate("window.__marker = 'same document'")

    shown = page.locator('section[data-part="running"] section[data-part="open-child"] pre[data-log]')
    expect(shown).to_contain_text("first line")
    with log.open("a") as appended:
        appended.write("second line\nthird line\n")
    expect(shown).to_contain_text("third line", timeout=10_000)
    assert shown.inner_text().startswith("first line\nsecond line"), shown.inner_text()
    assert page.evaluate("window.__marker") == "same document", "the log following reloaded the page"


def test_the_open_cards_run_line_closes_it_and_clicking_again_reopens_it(harness):
    root, _ = open_log_fixture(harness, "ledger-open-toggle")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/?open=demo-1")
    page.evaluate("window.__marker = 'same document'")
    opened = page.locator('section[data-part="open-child"]')
    expect(opened).to_have_count(1)

    page.locator('section[data-part="running"] a[aria-label="Close Child log"]').click()
    page.wait_for_url(url + "/")
    expect(opened).to_have_count(0)
    expect(page.locator('section[data-part="running"] li')).to_have_count(1)

    page.locator('section[data-part="running"] a[aria-label="Open Child log"]').click()
    page.wait_for_url(url + "/?open=demo-1")
    expect(opened.locator("pre[data-log]")).to_contain_text("first line")
    assert page.evaluate("window.__marker") == "same document", "closing or reopening the log loaded the page again"


def test_a_second_click_on_a_cards_toggle_while_its_open_is_fetching_drops_the_open(harness):
    root, _ = open_log_fixture(harness, "undo-open-fetch")
    url = harness.serve(root)
    page = harness.page(width=800)
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.goto(url + "/")
    page.evaluate("window.__marker = 'same document'")
    entries = page.evaluate("history.length")
    held = []
    asked = re.compile(r"/api/v0/history(\?.*)?$")
    page.route(asked, lambda route: held.append(route))
    toggle = page.locator('section[data-part="running"] a[aria-label="Open Child log"]')

    toggle.click()
    wait_for_held(page, held, 1)
    # Long enough for the wait bar to come up, so the undo has a bar to take down.
    page.wait_for_timeout(450)
    assert progress_bar_is_shown(page), "the wait bar never came up for the held open"
    toggle.click()
    assert not progress_bar_is_shown(page), "the undo left the wait bar on"

    for route in held:
        route.continue_()
    page.unroute(asked)
    page.wait_for_timeout(500)
    expect(page.locator('section[data-part="open-child"]')).to_have_count(0)
    assert page.url == url + "/", page.url
    assert page.evaluate("history.length") == entries, "the undone open pushed a history entry"
    assert page.evaluate("window.__marker") == "same document"
    assert not progress_bar_is_shown(page)
    assert errors == [], errors


def test_loading_the_ledger_with_open_opens_that_child_and_an_unknown_id_opens_nothing(harness):
    root, _ = open_log_fixture(harness, "ledger-open-load")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/?open=demo-1")
    expect(page.locator('section[data-part="running"] li section[data-part="open-child"] pre[data-log]')).to_contain_text(
        "first line"
    )

    with page.expect_response("**/api/v0/children/nobody-9") as asked:
        response = page.goto(url + "/?open=nobody-9")
    assert response.status == 200, response.status
    assert asked.value.status == 404, asked.value.status
    expect(page.locator('section[data-part="running"] li')).to_have_count(1)
    expect(page.locator('section[data-part="open-child"]')).to_have_count(0)
    expect(page.locator("main h1")).not_to_have_text("Not found")


def finished_child_fixture(harness, name, log_text=None, removal_days=None):
    """The Ledger with two finished Children, the newer of which (`child_id(2)`) names a Child log:
    one holding `log_text`, or, when that is None, a path that is not there."""
    root = harness.state_root(name)
    seeded_history(root, 2)
    log = str(root.write_log("finished.log", log_text)) if log_text is not None else "/nonexistent/finished.log"
    root.end_child(child_id(2), child_log=log)
    root.write_status(size=2, projects=[{"name": "demo"}], removal_days=removal_days)
    return root


def test_clicking_a_history_row_opens_its_logs_inside_it_without_a_page_load_and_clicking_again_closes_them(harness):
    root = finished_child_fixture(harness, "history-open", log_text="finished line\n")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/")
    expect(page.locator('section[data-part="history"] li')).to_have_count(2)
    expect(page.locator('section[data-part="open-child"]')).to_have_count(0)
    page.evaluate("window.__marker = 'same document'")

    page.locator('section[data-part="history"] a[aria-label="Open Child log"]').first.click()
    page.wait_for_url(url + f"/?open={child_id(2)}")
    shown = page.locator('section[data-part="history"] li.open section[data-part="open-child"]')
    expect(shown).to_have_count(1)
    expect(shown.locator("pre[data-log]")).to_contain_text("finished line")
    expect(page.locator('section[data-part="history"] li.open')).to_have_count(1)
    assert page.evaluate("window.__marker") == "same document", "opening the log loaded the page again"

    page.locator('section[data-part="history"] a[aria-label="Close Child log"]').first.click()
    page.wait_for_url(url + "/")
    expect(page.locator('section[data-part="open-child"]')).to_have_count(0)
    expect(page.locator('section[data-part="history"] li.open')).to_have_count(0)
    expect(page.locator('section[data-part="history"] li')).to_have_count(2)
    assert page.evaluate("window.__marker") == "same document", "closing the log loaded the page again"


def test_a_finished_childs_log_that_was_pruned_says_pruned_in_its_row(harness):
    root = finished_child_fixture(harness, "history-pruned", removal_days=1)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + f"/?open={child_id(2)}")

    shown = page.locator('section[data-part="history"] li.open section[data-part="open-child"]')
    expect(shown.get_by_text("pruned", exact=True)).to_be_visible()


def test_changing_a_history_filter_with_a_child_open_keeps_it_open(harness):
    root = finished_child_fixture(harness, "history-open-filter", log_text="finished line\n")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + f"/?open={child_id(2)}")
    shown = page.locator('section[data-part="history"] li.open section[data-part="open-child"]')
    expect(shown.locator("pre[data-log]")).to_contain_text("finished line")
    page.evaluate("window.__marker = 'same document'")

    page.locator('section[data-part="history"] a[href*="project=demo"]').first.click()
    page.wait_for_url(re.compile(r"project=demo"))
    query = parse_qs(urlparse(page.url).query)
    assert query == {"open": [child_id(2)], "project": ["demo"]}, page.url
    expect(shown.locator("pre[data-log]")).to_contain_text("finished line")
    expect(page.locator('section[data-part="open-child"]')).to_have_count(1)
    assert page.evaluate("window.__marker") == "same document", "the filter loaded the page again"


RECORD_SHADES = """() => {
  window.shades = [];
  window.shadeEnded = false;
  for (const type of ['transitionrun', 'transitionend']) {
    document.addEventListener(type, (event) => {
      if (event.target.matches('section[data-part="open-child"]')) {
        window.shades.push({
          type, property: event.propertyName, connected: event.target.isConnected,
        });
        if (type === 'transitionend' && event.propertyName === 'height') {
          window.shadeEnded = true;
          window.shadeHeight = event.target.getBoundingClientRect().height;
        }
      }
    }, true);
  }
}"""

SHADE_SECTION = 'section[data-part="running"] li section[data-part="open-child"]'
STYLE_GONE = "!document.querySelector('section[data-part=\"open-child\"]').hasAttribute('style')"


def settled(page, expression, seconds=3):
    """Polls a page expression until it is truthy. Not `wait_for_function` with a string: it evaluates the string in
    the page on every poll after the first, which the app's CSP refuses (`script-src` has no `unsafe-eval`). Its
    arrow-function form works, but the driver waits one way, through here."""
    for _ in range(seconds * 20):
        if page.evaluate(expression):
            return
        page.wait_for_timeout(50)
    raise AssertionError(f"never true: {expression}")


def shade_fixture(harness, name):
    """One running Child with a long log, so the open log view has a height worth drawing."""
    return open_log_fixture(harness, name, "".join(f"line {n}\n" for n in range(40)))


def test_opening_a_child_on_the_ledger_draws_its_logs_down_to_their_full_size(harness):
    root, _ = shade_fixture(harness, "shade-open")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    link = page.locator('section[data-part="running"] a[aria-label="Open Child log"]')
    expect(link).to_have_count(1)

    page.evaluate(RECORD_SHADES)
    link.click()
    section = page.locator(SHADE_SECTION)
    expect(section).to_have_count(1)
    settled(page, "window.shadeEnded")

    events = page.evaluate("window.shades")
    assert {"type": "transitionrun", "property": "height", "connected": True} in events, events
    # The page's own listener on the section runs after this capture-phase one.
    settled(page, STYLE_GONE)
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    height = section.evaluate("el => el.getBoundingClientRect().height")
    assert section.evaluate("el => el.getAttribute('style')") is None
    ended = page.evaluate("window.shadeHeight")
    assert abs(ended - height) < 1, f"the shade ended at {ended}, short of the {height} it drew down to"

    page.goto(url + "/?open=demo-1")
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    unshaded = section.evaluate("el => el.getBoundingClientRect().height")
    assert height == unshaded, f"shaded {height}, as loaded {unshaded}"


GROW_WATCH = """() => {
  window.grown = false;
  new MutationObserver((records) => {
    if (records.some((r) => r.attributeName === 'data-grow')) window.grown = true;
  }).observe(document.body, { attributes: true, subtree: true, attributeFilter: ['data-grow'] });
}"""


def shaded_open(page, link, section):
    """Clicks `link` and returns the shades recorded as `section`'s logs open, and whether a data-grow was ever set."""
    page.evaluate(RECORD_SHADES)
    page.evaluate(GROW_WATCH)
    link.click()
    expect(section).to_have_count(1)
    settled(page, "window.shadeEnded")
    settled(page, STYLE_GONE)
    return page.evaluate("window.shades"), page.evaluate("window.grown")


def test_opening_a_history_row_draws_its_logs_down_from_nothing_without_growing_out_of_a_peek(harness):
    root = finished_child_fixture(harness, "shade-history-open", log_text="".join(f"line {n}\n" for n in range(40)))
    page = harness.page(width=800, reduced_motion=False)
    page.goto(harness.serve(root) + "/")
    link = page.locator('section[data-part="history"] a[aria-label="Open Child log"]').first
    section = page.locator('section[data-part="history"] li section[data-part="open-child"]')
    events, grown = shaded_open(page, link, section)
    assert {"type": "transitionrun", "property": "height", "connected": True} in events, events
    assert not grown, "a History row's logs grew out of a peek"


def test_opening_a_running_card_with_no_peek_draws_its_logs_down_from_nothing_without_growing_out_of_a_peek(harness):
    root, _ = open_log_fixture(harness, "shade-no-peek-open", "\n" * 40)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(harness.serve(root) + "/")
    assert page.locator('section[data-part="running"] pre.peek').count() == 0
    link = page.locator('section[data-part="running"] a[aria-label="Open Child log"]')
    events, grown = shaded_open(page, link, page.locator(SHADE_SECTION))
    assert {"type": "transitionrun", "property": "height", "connected": True} in events, events
    assert not grown, "a card with no peek grew its logs out of one"


READABLE_START = """() => {
  window.firstGrow = null;
  const card = document.querySelector('section[data-part="running"] li[data-colour]');
  const frame = () => {
    const panel = card.querySelector('section[data-part="open-child"]');
    const entry = panel?.querySelector('ol[data-readable] > li[data-kind="speech"]');
    if (window.firstGrow === null && panel?.hasAttribute('data-grow') && entry) {
      window.firstGrow = getComputedStyle(entry).color;
    }
    if (window.sampling) requestAnimationFrame(frame);
  };
  window.sampling = true;
  frame();
}"""


def channels(colour):
    return [float(n) for n in re.findall(r"[\d.]+", colour)[:3]]


def closed_readable_card(harness, name):
    """A Running card whose Readable tab was open and closed again, so going back opens it on that tab. Returns the
    page, the open Panel's locator, the Readable entries' locator, and the peek's muted colour as channels."""
    root = harness.state_root(name)
    log = root.write_log("demo-1.log", "".join(f"line {n}\n" for n in range(40)))
    speech = "".join(
        json.dumps({"type": "assistant", "message": {"content": [{"type": "text", "text": f"said {n}"}]}}) + "\n"
        for n in range(30)
    )
    other = root.write_log("demo-1-pass-1.log", speech)
    running_child(root, child_log=str(log), pass_logs=json.dumps([str(other)]))
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    page = harness.page(width=800, reduced_motion=False)
    page.goto(harness.serve(root) + "/")
    page.locator('section[data-part="running"] a[aria-label="Open Child log"]').click()
    section = page.locator(SHADE_SECTION)
    section.get_by_role("link", name="Pass log 1").click()
    rows = section.locator("ol[data-readable] > li[data-kind='speech']")
    expect(rows).to_have_count(30)
    settled(page, STYLE_GONE)
    section.locator("a.close").click()
    expect(section).to_have_count(0)
    peek = page.locator('section[data-part="running"] pre.peek')
    expect(peek).to_be_visible()
    muted = channels(peek.evaluate("el => getComputedStyle(el).color"))
    return page, section, rows, muted


def test_opening_on_the_readable_tab_starts_its_entries_in_the_peeks_muted_colour_and_draws_them_to_their_own(harness):
    page, section, rows, muted = closed_readable_card(harness, "fold-open-readable")

    # Back to the open card: the page opens it on the Readable tab, as a link with `tab` does.
    page.evaluate(READABLE_START)
    page.go_back()
    expect(rows).to_have_count(30)
    settled(page, STYLE_GONE)
    page.wait_for_timeout(200)
    page.evaluate("window.sampling = false")
    first = channels(page.evaluate("window.firstGrow"))
    own = channels(rows.first.evaluate("el => getComputedStyle(el).color"))

    def apart(a, b):
        return sum(abs(x - y) for x, y in zip(a, b))

    assert apart(muted, own) > 60, (muted, own)
    assert apart(first, muted) <= apart(muted, own) / 4, (first, muted, own)
    assert apart(own, first) > apart(muted, own) / 2, (first, muted, own)


def closing_shade(harness, name, closer, peeked=True):
    """Opens the shade fixture's Child, lets that settle, clicks `closer`, and returns the shades recorded.
    With `peeked` the log has a peek for the close to end at; a blank log has none, and the close ends at nothing."""
    text = "".join(f"line {n}\n" for n in range(40)) if peeked else "\n" * 40
    root, _ = open_log_fixture(harness, name, text)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    page.locator('section[data-part="running"] a[aria-label="Open Child log"]').click()
    section = page.locator(SHADE_SECTION)
    expect(section.locator("pre[data-log]")).to_be_visible()
    if peeked:
        expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    settled(page, STYLE_GONE)
    opened = section.evaluate("el => el.getBoundingClientRect().height")

    page.evaluate(RECORD_SHADES)
    page.locator(closer).click()
    settled(page, "window.shadeEnded")
    expect(section).to_have_count(0)
    ended = page.evaluate("window.shadeHeight")
    if peeked:
        peek = page.locator('section[data-part="running"] pre.peek')
        expect(peek).to_be_visible()
        height = peek.evaluate("el => el.getBoundingClientRect().height")
        assert abs(ended - height) < 1, f"the shade ended at {ended}, not at the peek's {height}"
    else:
        assert page.locator('section[data-part="running"] pre.peek').count() == 0
        assert ended < opened / 2, f"the shade ended at {ended}, not well below the {opened} it was drawn up from"
    return page.evaluate("window.shades")


def test_closing_a_child_on_the_ledger_draws_its_logs_up_before_they_are_removed(harness):
    events = closing_shade(harness, "shade-close", f"{SHADE_SECTION} a.close")
    assert {"type": "transitionrun", "property": "height", "connected": True} in events, events
    assert {"type": "transitionend", "property": "height", "connected": True} in events, events


def test_closing_a_running_card_with_no_peek_draws_its_logs_up_to_nothing(harness):
    events = closing_shade(harness, "shade-no-peek", f"{SHADE_SECTION} a.close", peeked=False)
    assert {"type": "transitionrun", "property": "height", "connected": True} in events, events
    assert {"type": "transitionend", "property": "height", "connected": True} in events, events


def test_the_run_line_toggle_draws_the_open_logs_up_before_they_are_removed(harness):
    events = closing_shade(harness, "shade-toggle", 'section[data-part="running"] a[aria-label="Close Child log"]')
    assert {"type": "transitionrun", "property": "height", "connected": True} in events, events
    assert {"type": "transitionend", "property": "height", "connected": True} in events, events


FRAME_HEIGHTS = """() => {
  window.frames = [];
  window.sampling = true;
  const card = document.querySelector('section[data-part="running"] li[data-colour]');
  const sample = () => {
    const panel = card.querySelector('section[data-part="open-child"]');
    const peek = card.querySelector(':scope > pre.peek');
    const drawn = (el) => el === null ? null : { display: getComputedStyle(el).display, opacity: Number(getComputedStyle(el).opacity) };
    window.frames.push({
      height: card.getBoundingClientRect().height,
      bottom: card.getBoundingClientRect().bottom,
      mark: card.querySelector(':scope > .request-mark')?.getBoundingClientRect().top ?? null,
      logs: panel !== null,
      panel: drawn(panel),
      peek: drawn(peek),
    });
    if (window.sampling) requestAnimationFrame(sample);
  };
  sample();
}"""


def pass_log_fixture(harness, name):
    """The shade fixture's running Child with a second tab, a Pass log whose lines are not the Child log's."""
    root = harness.state_root(name)
    log = root.write_log("demo-1.log", "".join(f"line {n}\n" for n in range(40)))
    other = root.write_log("demo-1-pass-1.log", "".join(f"pass {n}\n" for n in range(40)))
    running_child(root, child_log=str(log), pass_logs=json.dumps([str(other)]))
    running = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    return root, log


def open_fixture(harness, name, other_tab=False, reduced_motion=False):
    """Opens the shade fixture's Child and returns the page and its settled Panel. With `other_tab` the Pass log is
    the tab shown, whose last lines are not the peek's."""
    root, _ = pass_log_fixture(harness, name) if other_tab else shade_fixture(harness, name)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=reduced_motion)
    page.goto(url + "/")
    page.locator('section[data-part="running"] a[aria-label="Open Child log"]').click()
    section = page.locator(SHADE_SECTION)
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    if other_tab:
        section.get_by_role("link", name="Pass log 1").click()
        expect(section.locator("pre[data-log]")).to_contain_text("pass 39")
    settled(page, STYLE_GONE)
    return page, section


def card_height_while_closing(harness, name, closer, other_tab=False, reduced_motion=False):
    """Opens the shade fixture's Child, closes it with `closer`, and returns the card's height at every frame of the
    close with the closed card's own height, measured after. With `other_tab` the Pass log is the tab shown at the
    close, whose last lines are not the peek's."""
    page, section = open_fixture(harness, name, other_tab, reduced_motion)
    page.evaluate(FRAME_HEIGHTS)
    page.locator(closer).click()
    expect(section).to_have_count(0)
    expect(page.locator("section[data-part=\"running\"] pre.peek")).to_be_visible()
    page.wait_for_timeout(200)
    frames = page.evaluate("window.sampling = false, window.frames")
    card = page.locator('section[data-part="running"] li[data-colour]')
    return frames, card.evaluate("el => el.getBoundingClientRect().height")


def assert_never_under_the_closed_card_nor_rising(frames, closed):
    heights = [f["height"] for f in frames]
    assert any(f["logs"] for f in frames[1:]) and len(heights) > 5, frames
    assert all(h >= closed - 0.5 for h in heights), (closed, heights)
    assert all(b <= a + 0.05 for a, b in zip(heights, heights[1:])), heights


def card_height_while_opening(harness, name, hold=False):
    """Opens the shade fixture's Child with motion allowed and returns the card's height at every frame from the click
    to the end of the open, with the closed card's own height. With `hold` the log's text is held back for a while, so
    the logs mount showing only a loading line."""
    root, _ = shade_fixture(harness, name)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    link = page.locator('section[data-part="running"] a[aria-label="Open Child log"]')
    expect(link).to_be_visible()
    closed = page.locator('section[data-part="running"] li[data-colour]').evaluate("el => el.getBoundingClientRect().height")
    held = []
    if hold:
        page.route(re.compile(r"/log/"), lambda route: held.append(route))
    page.evaluate(FRAME_HEIGHTS)
    link.click()
    section = page.locator(SHADE_SECTION)
    expect(section).to_have_count(1)
    if hold:
        wait_for_held(page, held, 1)
        page.wait_for_timeout(150)
        for route in held:
            route.continue_()
        page.unroute(re.compile(r"/log/"))
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    settled(page, STYLE_GONE)
    page.wait_for_timeout(200)
    return page.evaluate("window.sampling = false, window.frames"), closed


def test_opening_a_running_card_never_dips_its_height_under_the_closed_card(harness):
    frames, closed = card_height_while_opening(harness, "fold-open")
    heights = [f["height"] for f in frames]
    assert len(heights) > 5 and any(h > closed + 20 for h in heights), heights
    assert all(h >= closed - 0.5 for h in heights), (closed, heights)


def test_opening_a_running_card_whose_logs_show_only_a_loading_line_never_dips_under_the_closed_card(harness):
    frames, closed = card_height_while_opening(harness, "fold-open-loading", hold=True)
    heights = [f["height"] for f in frames]
    assert len(heights) > 5 and any(h > closed + 20 for h in heights), heights
    assert all(h >= closed - 0.5 for h in heights), (closed, heights)


OPEN_FRAMES = """() => {
  window.opened = [];
  window.sampling = true;
  const card = document.querySelector('section[data-part="running"] li[data-colour]');
  const sample = () => {
    const panel = card.querySelector('section[data-part="open-child"]');
    const tabs = panel?.querySelector('.tabs');
    const box = (el) => el.getBoundingClientRect();
    window.opened.push({
      height: box(card).height,
      grow: panel?.hasAttribute('data-grow') ?? false,
      tabsTop: tabs ? box(tabs).top - box(panel).top : null,
      tabsOpacity: tabs ? Number(getComputedStyle(tabs).opacity) : null,
      bottom: panel ? box(panel).bottom : null,
    });
    if (window.sampling) requestAnimationFrame(sample);
  };
  sample();
}"""


def test_an_opening_running_card_ends_at_its_resting_height_with_its_tabs_in_view_and_opaque(harness):
    root, _ = shade_fixture(harness, "fold-open-rest")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    link = page.locator('section[data-part="running"] a[aria-label="Open Child log"]')
    expect(link).to_be_visible()
    page.evaluate(OPEN_FRAMES)
    link.click()
    section = page.locator(SHADE_SECTION)
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    settled(page, STYLE_GONE)
    page.wait_for_timeout(200)
    frames = page.evaluate("window.sampling = false, window.opened")

    growing = [f for f in frames if f["grow"]]
    assert len(growing) > 5, frames
    last = growing[-1]
    rested = frames[-1]
    assert not rested["grow"], rested
    # The last frame of the grow and the first of the rest: no step, so no snap at the end.
    step = abs(rested["height"] - last["height"])
    assert step <= 1, (step, [f["height"] for f in frames])
    # The tabs fade outlasts the height, so only the rest must find them opaque.
    assert last["tabsTop"] >= -0.5, last
    assert rested["tabsTop"] >= -0.5 and rested["tabsOpacity"] == 1, rested


def test_opening_a_running_card_whose_short_log_has_long_wrapping_lines_grows_with_no_step_at_the_end(harness):
    # The log stays under its 70vh cap, so its height is its text's, which wraps by the side padding it rests with.
    lines = "".join(f"L{n}" + "x" * (94 + n) + "\n" for n in range(8))
    root, _ = open_log_fixture(harness, "fold-open-wrapping", lines)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    link = page.locator('section[data-part="running"] a[aria-label="Open Child log"]')
    expect(link).to_be_visible()
    page.evaluate(OPEN_FRAMES)
    link.click()
    section = page.locator(SHADE_SECTION)
    expect(section.locator("pre[data-log]")).to_contain_text("L7")
    settled(page, STYLE_GONE)
    page.wait_for_timeout(200)
    frames = page.evaluate("window.sampling = false, window.opened")

    growing = [f for f in frames if f["grow"]]
    assert len(growing) > 5, frames
    rested = frames[-1]
    assert not rested["grow"], rested
    step = abs(rested["height"] - growing[-1]["height"])
    assert step <= 1, (step, [f["height"] for f in frames])


def test_opening_a_running_card_whose_short_log_needs_no_scrollbar_keeps_its_wrapping_to_the_end_with_the_scrollbar_shown(harness):
    # 94 and 95 columns wrap only beside a scrollbar's share of the width, so a log that keeps no scrollbar
    # at rest must not grow as though it kept one.
    lines = "".join("x" * (94 + n % 2) + "\n" for n in range(6))
    root, _ = open_log_fixture(harness, "fold-open-no-scrollbar", lines)
    url = harness.serve(root)
    page = harness.page(width=800, scrollbars=True, reduced_motion=False)
    page.goto(url + "/")
    link = page.locator('section[data-part="running"] a[aria-label="Open Child log"]')
    expect(link).to_be_visible()
    page.evaluate(OPEN_FRAMES)
    link.click()
    section = page.locator(SHADE_SECTION)
    expect(section.locator("pre[data-log]")).to_contain_text("x" * 94)
    settled(page, STYLE_GONE)
    page.wait_for_timeout(200)
    frames = page.evaluate("window.sampling = false, window.opened")

    overflows = page.evaluate("(() => { const p = document.querySelector('pre[data-log]'); return p.scrollHeight > p.clientHeight; })()")
    assert not overflows, "the log overflows at rest, so it keeps a scrollbar"
    growing = [f for f in frames if f["grow"]]
    assert len(growing) > 5, frames
    rested = frames[-1]
    assert not rested["grow"], rested
    step = abs(rested["height"] - growing[-1]["height"])
    assert step <= 1, (step, [f["height"] for f in frames])


OPEN_EDGES = """() => {
  window.opening = [];
  window.sampling = true;
  const card = document.querySelector('section[data-part="running"] li[data-colour]');
  const sample = () => {
    const panel = card.querySelector('section[data-part="open-child"]');
    const logs = panel?.querySelector('pre[data-log]');
    const close = panel?.querySelector('a.close');
    if (logs && close) {
      const box = getComputedStyle(logs);
      window.opening.push({
        grow: panel.hasAttribute('data-grow'),
        log: logs.getBoundingClientRect().right,
        close: close.getBoundingClientRect().right,
        overflowY: box.overflowY,
        bar: logs.offsetWidth - logs.clientWidth - parseFloat(box.borderLeftWidth) - parseFloat(box.borderRightWidth),
        overflows: logs.scrollHeight > logs.clientHeight,
      });
    }
    if (window.sampling) requestAnimationFrame(sample);
  };
  sample();
}"""


def test_opening_with_the_scrollbar_shown_keeps_the_log_views_right_edge_and_the_close_link_where_they_rest(harness):
    root, _ = shade_fixture(harness, "fold-open-scrollbar")
    url = harness.serve(root)
    page = harness.page(width=800, scrollbars=True, reduced_motion=False)
    page.goto(url + "/")
    link = page.locator('section[data-part="running"] a[aria-label="Open Child log"]')
    expect(link).to_be_visible()
    page.evaluate(OPEN_EDGES)
    link.click()
    section = page.locator(SHADE_SECTION)
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    settled(page, STYLE_GONE)
    page.wait_for_timeout(200)
    frames = page.evaluate("window.sampling = false, window.opening")

    rested = frames[-1]
    growing = [f for f in frames if f["grow"]]
    assert not rested["grow"] and rested["bar"] > 0 and rested["overflows"], rested
    assert len(growing) > 5, frames
    for key in ("log", "close"):
        xs = [f[key] for f in frames]
        assert max(xs) - min(xs) <= 0.1, (key, xs)
    # Its scrollbar waits for the end of the grow, so the text box has the width it keeps beside the scrollbar.
    assert all(f["overflowY"] == "hidden" and f["bar"] == 0 for f in growing), growing
    assert rested["overflowY"] != "hidden", rested


INTERRUPTED_OPEN = """async () => {
  window.frames = [];
  window.sampling = true;
  const card = document.querySelector('section[data-part="running"] li[data-colour]');
  const sample = () => {
    const panel = card.querySelector('section[data-part="open-child"]');
    const logs = panel?.querySelector('pre[data-log]');
    const box = (el) => el.getBoundingClientRect();
    window.frames.push({
      height: box(card).height,
      panelOver: panel ? box(panel).bottom - box(card).bottom : null,
      logsOver: logs ? box(logs).bottom - box(card).bottom : null,
    });
    if (window.sampling) requestAnimationFrame(sample);
  };
  sample();
  const frame = () => new Promise((resolve) => requestAnimationFrame(resolve));
  const panel = () => card.querySelector('section[data-part="open-child"]');
  document.querySelector('section[data-part="running"] a[aria-label="Open Child log"]').click();
  while (!panel()?.hasAttribute('data-grow')) await frame();
  for (let n = 0; n < 6; n++) await frame();
  window.growing = panel().hasAttribute('data-grow');
  window.closedAt = window.frames.length;
  panel().querySelector('a.close').click();
}"""


def test_closing_partway_through_an_open_starts_from_the_cards_height_and_never_draws_the_logs_past_its_bottom(harness):
    root, _ = shade_fixture(harness, "fold-interrupt")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    expect(page.locator('section[data-part="running"] a[aria-label="Open Child log"]')).to_be_visible()
    closed = page.locator('section[data-part="running"] li[data-colour]').evaluate("el => el.getBoundingClientRect().height")
    page.evaluate(INTERRUPTED_OPEN)
    assert page.evaluate("window.growing")
    expect(page.locator(SHADE_SECTION)).to_have_count(0)
    expect(page.locator('section[data-part="running"] pre.peek')).to_be_visible()
    page.wait_for_timeout(300)
    frames = page.evaluate("window.sampling = false, window.frames")
    at = page.evaluate("window.closedAt")
    opening, closing = frames[:at], frames[at:]
    heights = [f["height"] for f in closing]
    assert len(closing) > 5 and opening[-1]["height"] > closed + 5, frames
    # Started from where the open had got to, not snapped to the open's end or to the closed card.
    assert heights[0] <= opening[-1]["height"] + 1 and heights[0] >= closed - 0.5, (opening[-1], heights)
    assert abs(heights[0] - opening[-1]["height"]) <= 25, (opening[-1], heights)
    assert all(h >= closed - 0.5 for h in heights), (closed, heights)
    assert all(b <= a + 0.05 for a, b in zip(heights, heights[1:])), heights
    for f in frames:
        assert f["panelOver"] is None or f["panelOver"] <= 0.5, f
        assert f["logsOver"] is None or f["logsOver"] <= 0.5, f
    assert abs(frames[-1]["height"] - closed) <= 0.5, frames[-1]
    assert page.locator("[data-grow], [data-fold]").count() == 0
    assert page.locator('section[data-part="running"] li[data-colour]').get_attribute("style") is None


READABLE_INTERRUPTED = """() => {
  window.runs = [];
  const card = document.querySelector('section[data-part="running"] li[data-colour]');
  const panel = () => card.querySelector('section[data-part="open-child"]');
  const entry = () => panel()?.querySelector('ol[data-readable] > li[data-kind="speech"]');
  // The close's draw of each entry's colour is followed as a transition, not sampled by frame: a frame that lands
  // late or not at all under load would leave the last one sampled short of where the colour ends up.
  document.addEventListener('transitionrun', (event) => {
    const el = event.target;
    if (event.propertyName !== 'color' || !el.matches('ol[data-readable] > li[data-kind]') || !el.closest('[data-fold]')) return;
    const run = el.getAnimations().find((a) => a instanceof CSSTransition && a.transitionProperty === 'color');
    if (!run) {
      window.runs.push({ to: null, inline: el.style.color, ended: null, missing: true });
      return;
    }
    const keyframes = run.effect.getKeyframes();
    const seen = { to: keyframes[keyframes.length - 1].color, inline: el.style.color, ended: null };
    window.runs.push(seen);
    run.finished.then(() => { seen.ended = true; }, () => { seen.ended = false; });
  }, true);
  const frame = () => new Promise((resolve) => requestAnimationFrame(resolve));
  // Not awaited: the page is sent back, which opens the card, only after this returns.
  (async () => {
    while (!(panel()?.hasAttribute('data-grow') && entry())) await frame();
    for (let n = 0; n < 2; n++) await frame();
    panel().querySelector('a.close').click();
    // Gone once the fold has ended and the swap has removed it. Waiting on its count from the test would pass at once,
    // as the page is sent back, which opens the card, only after the script returns.
    while (panel()) await new Promise((resolve) => setTimeout(resolve, 20));
    window.folded = true;
  })();
}"""


def test_closing_partway_through_an_open_on_the_readable_tab_draws_its_entries_to_the_peeks_muted_colour(harness):
    page, section, rows, muted = closed_readable_card(harness, "fold-interrupt-readable")
    page.evaluate(READABLE_INTERRUPTED)
    page.go_back()
    settled(page, "window.folded === true", seconds=15)
    expect(page.locator('section[data-part="running"] pre.peek')).to_be_visible()
    runs = page.evaluate("window.runs")

    def apart(a, b):
        return sum(abs(x - y) for x, y in zip(a, b))

    assert runs, "no entry's colour was drawn by the close"
    assert not any(r.get("missing") for r in runs), ("an entry's colour transition was not found", runs)
    # Drawn to muted, with no inline colour to hold it off that, and to the end: the swap that removes the Panel
    # did not cut it short.
    assert all(apart(channels(r["to"]), muted) <= 1 for r in runs), (runs, muted)
    assert all(r["inline"] == "" for r in runs), runs
    assert all(r["ended"] is True for r in runs), runs


def test_closing_an_open_running_card_with_its_close_link_never_dips_its_height_under_the_closed_card(harness):
    frames, closed = card_height_while_closing(harness, "fold-close", f"{SHADE_SECTION} a.close")
    assert_never_under_the_closed_card_nor_rising(frames, closed)


def test_closing_an_open_running_card_with_its_run_line_toggle_never_dips_its_height_under_the_closed_card(harness):
    frames, closed = card_height_while_closing(
        harness, "fold-toggle", 'section[data-part="running"] a[aria-label="Close Child log"]'
    )
    assert_never_under_the_closed_card_nor_rising(frames, closed)


def drawn_together(frame):
    """Whether the frame has both the Panel and the peek on show."""
    return all(f and f["display"] != "none" for f in (frame["panel"], frame["peek"]))


def test_closing_with_a_tab_whose_last_lines_differ_from_the_peek_crossfades_the_two_and_the_card_never_dips(harness):
    frames, closed = card_height_while_closing(
        harness, "fold-crossfade", f"{SHADE_SECTION} a.close", other_tab=True
    )
    assert_never_under_the_closed_card_nor_rising(frames, closed)
    mid = [f for f in frames if drawn_together(f) and 0 < f["panel"]["opacity"] < 1 and 0 < f["peek"]["opacity"] < 1]
    assert len(mid) >= 2, [(f["panel"], f["peek"]) for f in frames if f["panel"]]
    # Linear over 120ms: the two opacities move together, as one fades out while the other fades in.
    assert all(abs(f["panel"]["opacity"] + f["peek"]["opacity"] - 1) < 0.2 for f in mid), mid
    assert frames[-1]["peek"]["opacity"] == 1, frames[-1]


def open_and_close_sampled(harness, name, sampler, closer=None, marked=False, **page_options):
    """Opens the shade fixture's Child on a page, runs the JS `sampler` function, closes with `closer` (the Close
    link by default), and returns the page once the logs are gone and the peek is back. With `marked` the Child can
    be aborted, and the card carries the mark of an abort that could not be asked when it is closed."""
    if marked:
        root, _, url, lock = abortable_running_child(harness, name, "".join(f"line {n}\n" for n in range(40)))
        lock.close()
    else:
        root, _ = shade_fixture(harness, name)
        url = harness.serve(root)
    page = harness.page(width=800, **page_options)
    page.goto(url + "/")
    page.locator('section[data-part="running"] a[aria-label="Open Child log"]').click()
    section = page.locator(SHADE_SECTION)
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    if marked:
        card = page.locator('section[data-part="running"] li')
        card.get_by_role("button", name="Abort", exact=True).click()
        card.get_by_role("button", name="Abort this Child").click()
        expect(card.get_by_role("status")).to_have_text(re.compile("Could not ask Katabatic to abort"))
    settled(page, STYLE_GONE)
    page.evaluate(sampler)
    page.locator(closer or f"{SHADE_SECTION} a.close").click()
    expect(section).to_have_count(0)
    expect(page.locator('section[data-part="running"] pre.peek')).to_be_visible()
    page.wait_for_timeout(200)
    return page


EDGES = """() => {
  window.edges = [];
  window.sampling = true;
  const log = document.querySelector('section[data-part="open-child"] pre[data-log]');
  const box = getComputedStyle(log);
  window.scrollbar = log.offsetWidth - log.clientWidth - parseFloat(box.borderLeftWidth) - parseFloat(box.borderRightWidth);
  window.overflows = log.scrollHeight > log.clientHeight;
  window.textWidth = () => log.clientWidth - parseFloat(getComputedStyle(log).paddingLeft) - parseFloat(getComputedStyle(log).paddingRight);
  window.textWidths = [window.textWidth()];
  // The close is set up in one task: the text box it leaves the log view with is the one it started with.
  new MutationObserver(() => window.textWidths.push(window.textWidth()))
    .observe(log.closest('section'), { attributes: true, attributeFilter: ['data-fold'] });
  const sample = () => {
    const panel = document.querySelector('section[data-part="open-child"]');
    const logs = panel?.querySelector('pre[data-log]');
    const close = panel?.querySelector('a.close');
    if (logs && close) {
      window.edges.push({ log: logs.getBoundingClientRect().right, close: close.getBoundingClientRect().right });
    }
    if (window.sampling) requestAnimationFrame(sample);
  };
  sample();
}"""


def test_closing_with_the_scrollbar_shown_keeps_the_log_views_right_edge_and_the_close_link_where_they_were(harness):
    page = open_and_close_sampled(harness, "fold-scrollbar", EDGES, scrollbars=True, reduced_motion=False)
    edges = page.evaluate("window.sampling = false, window.edges")
    bar = page.evaluate("window.scrollbar")
    assert bar > 0 and page.evaluate("window.overflows"), f"no scrollbar to hide: {bar}"
    assert len(edges) > 5, edges
    print(f"scrollbar {bar}px; {len(edges)} frames; right edges {min(e['log'] for e in edges)}..{max(e['log'] for e in edges)}")
    for key in ("log", "close"):
        xs = [e[key] for e in edges]
        assert max(xs) - min(xs) <= 0.1, (key, xs)
    assert all(abs(e["log"] - e["close"]) <= abs(edges[0]["log"] - edges[0]["close"]) + 0.1 for e in edges), edges
    # Its scrollbar goes as the close starts, its width given to the padding: no line wraps anew.
    before, after = page.evaluate("window.textWidths")[:2]
    assert abs(before - after) <= 0.1, (before, after)


# Runs just before the Panel is taken off the page, when the handover is over, and leaves what it found in
# `window.handover`: the lines of the log view and of the peek, with `shown` for whether both were on show.
HANDOVER = """() => {
  window.handover = null;
  const lines = (el, within) => {
    const range = document.createRange();
    range.selectNodeContents(el);
    const rects = [...range.getClientRects()]
      .filter((r) => r.width > 0 && r.top >= within.top - 0.5 && r.bottom <= within.bottom + 0.5)
      .sort((a, b) => a.bottom - b.bottom);
    const found = [];
    for (const r of rects) {
      const last = found[found.length - 1];
      if (last && Math.abs(last.bottom - r.bottom) < 0.3) last.left = Math.min(last.left, r.left);
      else found.push({ left: r.left, bottom: r.bottom });
    }
    return found;
  };
  // The Panel's style is its own to set `display` on; a stand-in for it sees that one write, before it lands.
  const panel = document.querySelector('section[data-part="open-child"]');
  const style = panel.style;
  Object.defineProperty(panel, 'style', {
    get: () => new Proxy(style, {
      get: (target, key) => (typeof target[key] === 'function' ? target[key].bind(target) : target[key]),
      set(target, key, value) {
        if (key === 'display' && value === 'none' && window.handover === null) {
          const peek = document.querySelector('section[data-part="running"] pre.peek');
          const within = peek.getBoundingClientRect();
          window.handover = {
            shown: getComputedStyle(peek).display !== 'none',
            log: lines(panel.querySelector('pre[data-log]'), within),
            peek: lines(peek, within),
          };
        }
        target[key] = value;
        return true;
      },
    }),
  });
}"""


def assert_lines_aligned_at_the_handover(found):
    assert found is not None and found["shown"], found
    log, peek = found["log"][::-1], found["peek"][::-1]
    assert len(peek) >= 3 and len(log) >= len(peek), found
    deltas = [(abs(a["left"] - b["left"]), abs(a["bottom"] - b["bottom"])) for a, b in zip(log, peek)]
    print(f"handover: {len(peek)} lines, left/bottom deltas {deltas}")
    assert all(left <= 0.1 and bottom <= 0.1 for left, bottom in deltas), (deltas, found)


def test_at_the_handover_the_log_views_last_lines_sit_where_the_peeks_do_and_the_swap_is_the_same_instant(harness):
    page = open_and_close_sampled(
        harness, "fold-handover", f"() => {{ ({HANDOVER})(); ({FRAME_HEIGHTS})(); }}", reduced_motion=False
    )
    frames = page.evaluate("window.sampling = false, window.frames")
    assert_lines_aligned_at_the_handover(page.evaluate("window.handover"))
    # The last lines read the same, so the Panel goes in the draw the peek comes: no frame has both, or neither.
    assert not any(drawn_together(f) for f in frames), frames
    assert all(f["panel"] is not None or f["peek"]["display"] != "none" for f in frames if f["peek"]), frames
    assert any(f["panel"] for f in frames) and frames[-1]["panel"] is None, frames


def test_closing_a_card_with_a_request_mark_folds_the_logs_into_the_peeks_place_and_the_mark_never_jumps(harness):
    # The mark sits under both the peek and the Panel, so the Panel lands on the peek's text, not a mark's height below.
    page = open_and_close_sampled(
        harness, "fold-marked", f"() => {{ ({HANDOVER})(); ({FRAME_HEIGHTS})(); }}", marked=True, reduced_motion=False
    )
    frames = page.evaluate("window.sampling = false, window.frames")
    assert_lines_aligned_at_the_handover(page.evaluate("window.handover"))
    closed = page.locator('section[data-part="running"] li[data-colour]').evaluate("el => el.getBoundingClientRect().height")
    assert_never_under_the_closed_card_nor_rising(frames, closed)
    # The mark only ever moves with the card's bottom edge, so it never jumps, up or down.
    gaps = [f["bottom"] - f["mark"] for f in frames]
    assert all(abs(g - gaps[0]) < 0.1 for g in gaps), gaps


def test_with_reduced_motion_a_running_card_swaps_its_logs_for_its_peek_in_one_draw(harness):
    frames, closed = card_height_while_closing(
        harness, "fold-reduced", f"{SHADE_SECTION} a.close", other_tab=True, reduced_motion=True
    )
    with_peek = [f for f in frames if f["peek"]]
    assert frames[0]["logs"] and not frames[-1]["logs"], frames
    assert not any(drawn_together(f) for f in with_peek), with_peek
    neither = [f for f in with_peek if f["peek"]["display"] == "none" and not (f["panel"] and f["panel"]["display"] != "none")]
    assert not neither, neither
    assert all(abs(f["height"] - closed) < 0.5 or f["logs"] for f in frames), [f["height"] for f in frames]


def close_during_a_fold(harness, name, second, other_tab=False, before_second=None):
    """Opens the shade fixture's Child, clicks its Close link, and 80ms later, inside the fold, clicks `second`. With
    `other_tab` the Pass log is the tab shown, whose last lines are not the peek's. `before_second` is called with the
    page just before the second click."""
    page, section = open_fixture(harness, name, other_tab)
    page.locator(f"{SHADE_SECTION} a.close").click()
    page.wait_for_timeout(80)
    assert page.evaluate("document.querySelector('section[data-part=\"open-child\"]').hasAttribute('data-fold')")
    if before_second:
        before_second(page)
    page.evaluate(f"document.querySelector('{second}').click()")
    return page, section


def test_a_second_close_inside_the_fold_leaves_the_card_closed_with_its_peek_shown(harness):
    # The card's own toggle is not a second close: a repeat of it takes the close back, as its own test says.
    closers = (f"{SHADE_SECTION} a.close",)
    for number, second in enumerate(closers):
        page, section = close_during_a_fold(harness, f"fold-twice-{number}", second)
        expect(section).to_have_count(0)
        # Past the first fold's end, where it is undone as overtaken.
        page.wait_for_timeout(600)
        expect(section).to_have_count(0)
        peek = page.locator('section[data-part="running"] li[data-colour] pre.peek')
        expect(peek).to_be_visible()
        assert peek.evaluate("el => !el.hidden && !el.hasAttribute('style') && !el.hasAttribute('data-fold')")
        page.close()


PEEK_OPACITY_SAMPLER = """() => {
  window.sampling = true;
  window.frames = [];
  const peek = document.querySelector('section[data-part="running"] li[data-colour] pre.peek');
  const sample = () => {
    window.frames.push({
      panel: !!document.querySelector('section[data-part="open-child"]'),
      opacity: Number(getComputedStyle(peek).opacity),
      hidden: peek.hidden || getComputedStyle(peek).display === 'none',
    });
    if (window.sampling) requestAnimationFrame(sample);
  };
  sample();
}"""


def test_a_second_click_on_a_cards_toggle_inside_the_close_takes_the_close_back(harness):
    errors = []
    toggle = 'section[data-part="running"] a[aria-label="Close Child log"]'
    page, section = close_during_a_fold(harness, "fold-undo", toggle, before_second=lambda page: page.on("pageerror", lambda e: errors.append(str(e))))
    url = page.url
    entries = page.evaluate("history.length")
    page.wait_for_timeout(800)
    expect(section).to_have_count(1)
    assert section.evaluate("el => !el.hasAttribute('style') && !el.hasAttribute('data-fold')")
    assert page.url == url and page.url.endswith("/?open=demo-1"), page.url
    assert page.evaluate("history.length") == entries, "the undone close pushed a history entry"
    assert not progress_bar_is_shown(page)
    assert errors == [], errors


SLOW_FOLD = """() => {
  const sheet = new CSSStyleSheet();
  // The tabs' fade is left short, so it has ended by the time the close is taken back.
  sheet.replaceSync(`
    section[data-fold], section[data-fold] pre[data-log], section[data-fold] ol[data-readable], section[data-fold] li[data-kind],
    pre.peek[data-fold] { transition-duration: 1.3s !important; }
    section[data-fold] .tabs { transition-duration: 0.2s !important; }`);
  document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
}"""

REVERSE_SAMPLER = """() => {
  window.sampling = true;
  window.frames = [];
  const card = document.querySelector('section[data-part="running"] li[data-colour]');
  const peek = card.querySelector(':scope > pre.peek');
  const sample = () => {
    const panel = card.querySelector('section[data-part="open-child"]');
    const logs = panel?.querySelector('pre[data-log]');
    const tabs = panel?.querySelector('.tabs');
    const box = (el) => el.getBoundingClientRect();
    window.frames.push({
      height: box(card).height,
      panelOver: panel ? box(panel).bottom - box(card).bottom : null,
      logsOver: logs ? box(logs).bottom - box(card).bottom : null,
      tabs: tabs ? Number(getComputedStyle(tabs).opacity) : null,
      peekShown: !peek.hidden && getComputedStyle(peek).display !== 'none',
    });
    if (window.sampling) requestAnimationFrame(sample);
  };
  sample();
}"""


def click_marking_frames(page, selector, also=None):
    """Click selector and return the sampler's frame count just before it, in one turn so no frame passes between them.

    With `also`, a JS expression read in the same turn before the click, return (its value, the count).
    """
    seen, at = page.evaluate(
        f"""s => {{
      const seen = {also or 'null'};
      const at = window.frames.length;
      document.querySelector(s).click();
      return [seen, at];
    }}""",
        selector,
    )
    return at if also is None else (seen, at)


def test_taking_a_close_back_while_it_is_moving_runs_it_backwards_with_no_jump_and_leaves_the_card_as_it_was(harness):
    errors = []
    page, section = open_fixture(harness, "fold-reverse")
    page.on("pageerror", lambda e: errors.append(str(e)))
    card = page.locator('section[data-part="running"] li[data-colour]')
    open_height = card.evaluate("el => el.getBoundingClientRect().height")
    page.evaluate(SLOW_FOLD)
    page.evaluate(REVERSE_SAMPLER)
    toggle = 'section[data-part="running"] a[aria-label="Close Child log"]'
    page.locator(toggle).click()
    # Read and clicked in one task, well into the close with the tabs' fade over: the slowed close moves between round
    # trips, and a stale height would make a later dip of a frame or two look like one under where it was taken back.
    taken = page.evaluate(
        """async ([toggle, open]) => {
          const card = document.querySelector('section[data-part="running"] li[data-colour]');
          const frame = () => new Promise((resolve) => requestAnimationFrame(resolve));
          let panel;
          for (let n = 0; n < 300; n++) {
            await frame();
            panel = document.querySelector('section[data-part="open-child"]');
            const tabs = panel?.querySelector('.tabs');
            if (panel?.hasAttribute('data-fold') && tabs && Number(getComputedStyle(tabs).opacity) < 0.05
              && card.getBoundingClientRect().height < open - 100) break;
          }
          const mid = card.getBoundingClientRect().height;
          const at = window.frames.length;
          const folding = panel?.hasAttribute('data-fold') === true;
          document.querySelector(toggle).click();
          return { at, mid, folding };
        }""",
        [toggle, open_height],
    )
    at, mid = taken["at"], taken["mid"]
    page.wait_for_timeout(1800)
    frames = page.evaluate("window.sampling = false, window.frames")
    assert 40 < mid < open_height - 20, (open_height, mid)
    assert taken["folding"], "the close had no data-fold when it was taken back"
    assert min(f["tabs"] for f in frames[:at] if f["tabs"] is not None) < 0.05, "the tabs' fade had not ended"
    heights = [f["height"] for f in frames]
    steps = [abs(b - a) for a, b in zip(heights, heights[1:])]
    # A snap back to open steps the whole way at once; the slowed motion moves a few pixels a frame.
    assert max(steps) < (open_height - mid) / 3, (max(steps), heights)
    tabs = [f["tabs"] for f in frames[at:] if f["tabs"] is not None]
    assert max(abs(b - a) for a, b in zip(tabs, tabs[1:])) < 0.7, tabs
    # Back up the way it came: the card grows again and never dips under where it was taken back.
    assert abs(heights[-1] - open_height) <= 0.5 and min(heights[at:]) >= mid - 1, (open_height, mid, heights[at:])
    assert any(mid + 10 < h < open_height - 10 for h in heights[at + 2 :]), heights[at:]
    for f in frames:
        assert f["panelOver"] is None or f["panelOver"] <= 0.5, f
        assert f["logsOver"] is None or f["logsOver"] <= 0.5, f
        assert not f["peekShown"], f
    expect(section).to_have_count(1)
    assert errors == [], errors
    left = page.evaluate("[...document.querySelectorAll('[data-fold], [data-grow]')].map(el => el.outerHTML.slice(0, 160))")
    assert left == [], left
    parts = "li[data-colour], li[data-colour] > pre.peek, li[data-colour] section[data-part='open-child'], li[data-colour] .tabs, li[data-colour] pre[data-log]"
    assert page.evaluate("parts => [...document.querySelectorAll(parts)].every(el => !el.hasAttribute('style'))", parts)
    assert page.evaluate("document.getAnimations().filter(a => a instanceof CSSTransition).length") == 0
    assert card.locator("pre.peek").evaluate("el => el.hidden")
    assert errors == [], errors


SLOW_CROSSFADE = """() => {
  const sheet = new CSSStyleSheet();
  sheet.replaceSync('pre.peek[data-fold] { transition-duration: 1.3s !important; }');
  document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
}"""

CARD_PARTS = "li[data-colour], li[data-colour] > pre.peek, li[data-colour] section[data-part='open-child'], li[data-colour] .tabs, li[data-colour] pre[data-log]"


def assert_card_rests_open(page, errors, opened):
    """The card is as an open one rests: its height, nothing inline or running, no peek on show."""
    frames = page.evaluate("window.sampling = false, window.frames")
    assert abs(frames[-1]["height"] - opened) <= 0.5, (opened, frames[-1])
    assert not frames[-1]["peekShown"], frames[-1]
    left = page.evaluate("[...document.querySelectorAll('[data-fold], [data-grow]')].map(el => el.outerHTML.slice(0, 160))")
    assert left == [], left
    assert page.evaluate("parts => [...document.querySelectorAll(parts)].every(el => !el.hasAttribute('style'))", CARD_PARTS)
    assert page.evaluate("document.getAnimations().filter(a => a instanceof CSSTransition).length") == 0
    assert page.locator('section[data-part="running"] li[data-colour] pre.peek').evaluate("el => el.hidden")
    assert errors == [], errors


def test_taking_a_close_back_in_its_crossfade_opens_the_logs_again_from_the_peek_with_no_jump(harness):
    errors = []
    page, section = open_fixture(harness, "fold-handover-undo", other_tab=True)
    page.on("pageerror", lambda e: errors.append(str(e)))
    card = page.locator('section[data-part="running"] li[data-colour]')
    opened = card.evaluate("el => el.getBoundingClientRect().height")
    page.evaluate(SLOW_CROSSFADE)
    page.evaluate(REVERSE_SAMPLER)
    toggle = 'section[data-part="running"] a[aria-label="Close Child log"]'
    page.locator(toggle).click()
    settled(
        page,
        """(() => { const peek = document.querySelector('li[data-colour] > pre.peek');
        const o = Number(getComputedStyle(peek).opacity); return peek.hasAttribute('data-fold') && o > 0.2 && o < 0.8; })()""",
    )
    at = click_marking_frames(page, toggle)
    page.wait_for_timeout(1500)
    frames = page.evaluate("window.frames")
    closed = min(f["height"] for f in frames)
    assert closed < opened - 40, (closed, opened)
    heights = [f["height"] for f in frames]
    assert max(abs(b - a) for a, b in zip(heights, heights[1:])) < (opened - closed) / 3, heights
    # The logs grow out of the peek: the card is at the closed height when the click lands, then rises to open.
    assert heights[at - 1] <= closed + 1, (closed, heights[at - 1])
    assert all(b >= a - 0.05 for a, b in zip(heights[at:], heights[at + 1 :])), heights[at:]
    assert any(closed + 10 < h < opened - 10 for h in heights[at:]), heights[at:]
    for f in frames:
        assert f["panelOver"] is None or f["panelOver"] <= 0.5, f
        assert f["logsOver"] is None or f["logsOver"] <= 0.5, f
    expect(section).to_have_count(1)
    assert_card_rests_open(page, errors, opened)


def assert_card_rests_closed(page, errors, closed):
    """The card is as a closed one rests: its height, the peek on show, nothing inline or running."""
    frames = page.evaluate("window.sampling = false, window.frames")
    assert abs(frames[-1]["height"] - closed) <= 0.5, (closed, frames[-1])
    assert frames[-1]["peekShown"], frames[-1]
    assert page.locator(SHADE_SECTION).count() == 0
    left = page.evaluate("[...document.querySelectorAll('[data-fold], [data-grow]')].map(el => el.outerHTML.slice(0, 160))")
    assert left == [], left
    assert page.evaluate("parts => [...document.querySelectorAll(parts)].every(el => !el.hasAttribute('style'))", CARD_PARTS)
    assert page.evaluate("document.getAnimations().filter(a => a instanceof CSSTransition).length") == 0
    assert page.locator('section[data-part="running"] li[data-colour] pre.peek').evaluate("el => !el.hidden")
    assert errors == [], errors


def test_closing_again_after_taking_a_close_back_restarts_it_from_where_the_reversal_has_got_to(harness):
    errors = []
    page, section = open_fixture(harness, "fold-restart")
    page.on("pageerror", lambda e: errors.append(str(e)))
    card = page.locator('section[data-part="running"] li[data-colour]')
    opened = card.evaluate("el => el.getBoundingClientRect().height")
    page.evaluate(SLOW_FOLD)
    page.evaluate(REVERSE_SAMPLER)
    toggle = 'section[data-part="running"] a[aria-label="Close Child log"]'
    page.locator(toggle).click()
    page.wait_for_timeout(600)
    page.evaluate(f"document.querySelector('{toggle}').click()")
    page.wait_for_timeout(250)
    at = click_marking_frames(page, toggle)
    page.wait_for_timeout(3000)
    frames = page.evaluate("window.frames")
    heights = [f["height"] for f in frames]
    closed = heights[-1]
    turned = max(heights[at - 1 : at + 10])
    assert closed + 40 < heights[at - 1] < opened - 20, (closed, opened, heights[at - 1])
    assert max(abs(b - a) for a, b in zip(heights, heights[1:])) < (opened - closed) / 3, heights
    # From where the reversal had got to, not from the open card: the height falls on from there.
    assert turned <= heights[at - 1] + 10, (heights[at - 1], turned)
    assert all(b <= a + 0.05 for a, b in zip(heights[at:], heights[at + 1 :])), heights[at:]
    for f in frames:
        assert f["panelOver"] is None or f["panelOver"] <= 0.5, f
        assert f["logsOver"] is None or f["logsOver"] <= 0.5, f
    assert_card_rests_closed(page, errors, closed)


def test_the_same_close_asked_for_again_waits_on_the_one_under_way_and_does_not_restart_it(harness):
    errors = []
    page, section = open_fixture(harness, "fold-repeat")
    page.on("pageerror", lambda e: errors.append(str(e)))
    card = page.locator('section[data-part="running"] li[data-colour]')
    opened = card.evaluate("el => el.getBoundingClientRect().height")
    page.evaluate(SLOW_FOLD)
    page.evaluate(REVERSE_SAMPLER)
    page.locator('section[data-part="running"] a[aria-label="Close Child log"]').click()
    page.wait_for_timeout(500)
    at = page.evaluate("window.frames.length")
    # Back is a second move that closes the same logs.
    page.go_back()
    page.wait_for_timeout(2500)
    frames = page.evaluate("window.frames")
    heights = [f["height"] for f in frames]
    closed = heights[-1]
    assert closed + 40 < heights[at - 1] < opened - 20, (closed, opened, heights[at - 1])
    assert max(abs(b - a) for a, b in zip(heights, heights[1:])) < (opened - closed) / 3, heights
    # One motion: the height falls all the way from the open card to the closed one.
    assert all(b <= a + 0.05 for a, b in zip(heights, heights[1:])), heights
    for f in frames:
        assert f["panelOver"] is None or f["panelOver"] <= 0.5, f
        assert f["logsOver"] is None or f["logsOver"] <= 0.5, f
    assert_card_rests_closed(page, errors, closed)


SLOW_GROW = """() => {
  const sheet = new CSSStyleSheet();
  sheet.replaceSync(`
    section[data-grow], section[data-grow] pre[data-log], section[data-grow] ol[data-readable], section[data-grow] li[data-kind]
    { transition-duration: 1.3s !important; }
    section[data-grow] .tabs { transition-duration: 0.2s !important; }`);
  document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
}"""


def test_taking_back_a_close_that_took_over_a_growing_open_ends_growing_on_with_no_jump(harness):
    errors = []
    page, section = open_fixture(harness, "fold-undo-grow")
    page.on("pageerror", lambda e: errors.append(str(e)))
    card = page.locator('section[data-part="running"] li[data-colour]')
    opened = card.evaluate("el => el.getBoundingClientRect().height")
    toggle = 'section[data-part="running"] a[aria-label="Close Child log"]'
    page.locator(toggle).click()
    expect(section).to_have_count(0)
    expect(page.locator('section[data-part="running"] pre.peek')).to_be_visible()
    page.wait_for_timeout(200)
    closed = card.evaluate("el => el.getBoundingClientRect().height")
    page.evaluate(SLOW_GROW)
    page.evaluate(SLOW_FOLD)
    page.evaluate(REVERSE_SAMPLER)
    page.locator('section[data-part="running"] a[aria-label="Open Child log"]').click()
    settled(page, f"document.querySelector('section[data-part=\"running\"] li[data-colour]').getBoundingClientRect().height > {closed + 60}")
    at = click_marking_frames(page, toggle)
    page.wait_for_timeout(300)
    assert page.evaluate("document.querySelector('section[data-part=\"open-child\"]').hasAttribute('data-fold')")
    page.evaluate(f"document.querySelector('{toggle}').click()")
    page.wait_for_timeout(3500)
    frames = page.evaluate("window.frames")
    heights = [f["height"] for f in frames]
    assert max(abs(b - a) for a, b in zip(heights, heights[1:])) < (opened - closed) / 3, heights
    assert max(heights) >= opened - 0.5, heights
    # The frame the Panel mounts in is the open's own, before it lays itself out.
    for f in frames[at:]:
        assert f["panelOver"] is None or f["panelOver"] <= 0.5, f
        assert f["logsOver"] is None or f["logsOver"] <= 0.5, f
    expect(section).to_have_count(1)
    assert_card_rests_open(page, errors, opened)


SLOW_FIFTH = """() => {
  // Every fold, grow, tabs and peek duration at five times its own in the page's style.
  const sheet = new CSSStyleSheet();
  sheet.replaceSync(`
    section[data-fold], section[data-fold] pre[data-log], section[data-fold] ol[data-readable], section[data-fold] li[data-kind],
    section[data-grow], section[data-grow] pre[data-log], section[data-grow] ol[data-readable], section[data-grow] li[data-kind]
    { transition-duration: 1.3s !important; }
    section[data-fold] .tabs, pre.peek[data-fold] { transition-duration: 0.6s !important; }
    section[data-grow] .tabs { transition-duration: 0.8s !important; transition-delay: 0.7s !important; }`);
  document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
}"""

BURST_SAMPLER = """() => {
  window.sampling = true;
  window.frames = [];
  if (!window.navigations) {
    window.navigations = [];
    for (const kind of ['pushState', 'replaceState']) {
      const real = history[kind].bind(history);
      history[kind] = (state, title, url) => {
        if (url !== undefined && url !== null) window.navigations.push([kind, String(url)]);
        return real(state, title, url);
      };
    }
  }
  const card = document.querySelector('section[data-part="running"] li[data-colour]');
  const peek = card.querySelector(':scope > pre.peek');
  const sample = () => {
    const logs = card.querySelector('section[data-part="open-child"] pre[data-log]');
    const bar = document.querySelector('.progress');
    const box = (el) => el.getBoundingClientRect();
    window.frames.push({
      height: box(card).height,
      logsOver: logs ? box(logs).bottom - box(card).bottom : null,
      peekShown: !peek.hidden && getComputedStyle(peek).display !== 'none',
      bar: bar !== null && box(bar).height > 0,
    });
    if (window.sampling) requestAnimationFrame(sample);
  };
  sample();
}"""

CLICK_RUN_LINE = """async (gaps) => {
  for (let i = 0; i <= gaps.length; i++) {
    document.querySelector('section[data-part="running"] a[aria-label$="Child log"]').click();
    if (i < gaps.length) await new Promise((done) => setTimeout(done, gaps[i]));
  }
}"""

RUN_LINE_BURSTS = [(2, [40]), (3, [150, 150]), (4, None), (5, None), (6, None), (7, None), (8, [150] * 7), (9, [40] * 8)]


def motion_is_over(page, open_after):
    """Waits for the card to be drawn open or closed and still, then a little longer to see it stay so."""
    settled(
        page,
        f"""(() => {{
          const logs = document.querySelector('section[data-part="open-child"] pre[data-log]');
          const shown = {str(open_after).lower()} ? logs !== null && logs.textContent.includes('line 39') : logs === null;
          return shown && document.querySelectorAll('[data-fold], [data-grow]').length === 0 && document.getAnimations().length === 0;
        }})()""",
        seconds=12,
    )
    page.wait_for_timeout(300)


def assert_logs_stayed_inside_the_card(page, where):
    frames = page.evaluate("window.frames")
    over = [f for f in frames if f["logsOver"] is not None and f["logsOver"] > 0.5]
    assert over == [], (where, over)
    assert not any(f["bar"] for f in frames), where


def assert_each_entry_is_one_committed_move(page, url, entries, where):
    """Only opens and closes that were drawn were pushed, one after the other from the closed card, none rewritten."""
    navigations = page.evaluate("window.navigations")
    addresses = [address for _, address in navigations]
    assert all(kind == "pushState" for kind, _ in navigations), (where, navigations)
    assert addresses == ["/?open=demo-1" if i % 2 == 0 else "/" for i in range(len(addresses))], (where, addresses)
    assert page.evaluate("history.length") - entries == len(addresses), (where, entries, addresses)
    assert page.url == url + (addresses[-1] if addresses else "/"), (where, page.url, addresses)


def run_line_bursts(harness, name, slow):
    root, _ = shade_fixture(harness, name)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    card = page.locator('section[data-part="running"] li[data-colour]')
    peek = page.locator('section[data-part="running"] pre.peek')
    page.goto(url + "/?open=demo-1")
    expect(page.locator(SHADE_SECTION + " pre[data-log]")).to_contain_text("line 39")
    settled(page, STYLE_GONE)
    opened = card.evaluate("el => el.getBoundingClientRect().height")
    page.goto(url + "/")
    expect(peek).to_be_visible()
    closed = card.evaluate("el => el.getBoundingClientRect().height")
    assert closed + 40 < opened, (closed, opened)
    rng = random.Random(717 + slow)
    for count, gaps in RUN_LINE_BURSTS:
        gaps = gaps or [rng.randint(40, 150) for _ in range(count - 1)]
        where = (count, gaps)
        page.goto(url + "/")
        expect(peek).to_be_visible()
        if slow:
            page.evaluate(SLOW_FIFTH)
        entries = page.evaluate("history.length")
        page.evaluate(BURST_SAMPLER)
        page.evaluate(CLICK_RUN_LINE, gaps)
        motion_is_over(page, count % 2 == 1)
        assert_logs_stayed_inside_the_card(page, where)
        assert_each_entry_is_one_committed_move(page, url, entries, where)
        if count % 2 == 1:
            assert_card_rests_open(page, errors, opened)
        else:
            assert_card_rests_closed(page, errors, closed)

        # One more click turns the Child the other way.
        page.evaluate(BURST_SAMPLER)
        page.locator('section[data-part="running"] a[aria-label$="Child log"]').click()
        motion_is_over(page, count % 2 == 0)
        assert_logs_stayed_inside_the_card(page, where)
        assert_each_entry_is_one_committed_move(page, url, entries, where)
        if count % 2 == 0:
            assert_card_rests_open(page, errors, opened)
        else:
            assert_card_rests_closed(page, errors, closed)
        assert not progress_bar_is_shown(page), where
        assert errors == [], (where, errors)


def test_a_burst_of_clicks_on_a_running_cards_run_line_leaves_it_open_or_closed_by_parity_and_one_more_turns_it(harness):
    run_line_bursts(harness, "burst-normal", slow=0)


def test_a_burst_of_clicks_on_a_running_cards_run_line_at_a_fifth_of_the_speed_leaves_it_open_or_closed_by_parity(harness):
    run_line_bursts(harness, "burst-slow", slow=1)


def test_a_double_click_on_the_close_link_leaves_the_child_closed(harness):
    root, _ = shade_fixture(harness, "burst-close-twice")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    card = page.locator('section[data-part="running"] li[data-colour]')
    close = f"{SHADE_SECTION} a.close"
    for how in ("dblclick", "40ms", "40ms at a fifth of the speed"):
        page.goto(url + "/?open=demo-1")
        expect(page.locator(SHADE_SECTION + " pre[data-log]")).to_contain_text("line 39")
        settled(page, STYLE_GONE)
        entries = page.evaluate("history.length")
        if how.endswith("speed"):
            page.evaluate(SLOW_FIFTH)
        page.evaluate(BURST_SAMPLER)
        if how == "dblclick":
            page.locator(close).dblclick()
        else:
            page.evaluate(
                """async () => {
                  const close = document.querySelector('section[data-part="open-child"] a.close');
                  close.click();
                  await new Promise((done) => setTimeout(done, 40));
                  close.click();
                }"""
            )
        motion_is_over(page, False)
        assert_logs_stayed_inside_the_card(page, how)
        closed = card.evaluate("el => el.getBoundingClientRect().height")
        assert page.url == url + "/", (how, page.url)
        assert page.evaluate("history.length") - entries == 1, how
        assert_card_rests_closed(page, errors, closed)
        assert not progress_bar_is_shown(page), how


def test_a_double_click_on_a_history_rows_close_toggle_leaves_the_child_closed(harness):
    # Only a Running card's toggle undoes a move; a History row's repeated click leaves its close to run.
    root = finished_child_fixture(harness, "history-close-twice", log_text="finished line\n")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.goto(url + f"/?open={child_id(2)}")
    row = 'section[data-part="history"] li.open'
    expect(page.locator(row + " pre[data-log]")).to_contain_text("finished line")
    settled(page, STYLE_GONE)
    # Held, the close is still pending when the second click lands, however fast the page would draw it.
    held = []
    asked = re.compile(r"/api/v0/history(\?.*)?$")
    page.route(asked, lambda route: held.append(route))
    page.evaluate(
        """async () => {
          const toggle = document.querySelector('section[data-part="history"] a[aria-label="Close Child log"]');
          toggle.click();
          await new Promise((done) => setTimeout(done, 100));
          toggle.click();
        }"""
    )
    wait_for_held(page, held, 1)
    for route in held:
        route.continue_()
    page.unroute(asked)
    expect(page.locator('section[data-part="open-child"]')).to_have_count(0)
    expect(page.locator(row)).to_have_count(0)
    assert page.url == url + "/", page.url
    assert errors == [], errors


def test_a_double_click_on_a_tab_link_inside_the_open_panel_ends_on_the_new_tab(harness):
    root, _ = pass_log_fixture(harness, "tab-twice")
    url = harness.serve(root)
    page = harness.page(width=800)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    held = []
    asked = re.compile(r"/api/v0/history(\?.*)?$")
    page.goto(url + "/?open=demo-1")
    section = page.locator(SHADE_SECTION)
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    settled(page, STYLE_GONE)
    page.route(asked, lambda route: held.append(route))
    page.evaluate(
        """async () => {
          const tab = [...document.querySelectorAll('section[data-part="open-child"] a')].find((a) => a.textContent.includes('Pass log 1'));
          tab.click();
          await new Promise((done) => setTimeout(done, 100));
          tab.click();
        }"""
    )
    wait_for_held(page, held, 1)
    for route in held:
        route.continue_()
    page.unroute(asked)
    expect(section.locator("pre[data-log]")).to_contain_text("pass 39")
    assert "tab=" in page.url, page.url
    assert errors == [], errors


def test_a_toggle_click_after_a_fragment_move_cancelled_its_open_opens_the_child_and_is_not_read_as_an_undo(harness):
    root, _ = shade_fixture(harness, "undo-after-fragment")
    url = harness.serve(root)
    page = harness.page(width=800)
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.goto(url + "/")
    held = []
    asked = re.compile(r"/api/v0/history(\?.*)?$")
    page.route(asked, lambda route: held.append(route))
    toggle = page.locator('section[data-part="running"] a[aria-label$="Child log"]')

    toggle.click()
    wait_for_held(page, held, 1)
    # A popstate to the page on show cancels the open's fetch and must forget its address.
    page.evaluate("location.hash = 'x'")
    for route in held:
        route.continue_()
    page.unroute(asked)
    page.wait_for_timeout(300)
    expect(page.locator('section[data-part="open-child"]')).to_have_count(0)

    toggle.click()
    expect(page.locator(SHADE_SECTION + " pre[data-log]")).to_contain_text("line 39")
    assert errors == [], errors


def test_a_second_close_inside_a_fold_from_another_tab_never_fades_the_shown_peek(harness):
    closers = (f"{SHADE_SECTION} a.close",)
    for number, second in enumerate(closers):
        page, section = close_during_a_fold(
            harness, f"fold-twice-tab-{number}", second, other_tab=True,
            before_second=lambda page: page.evaluate(PEEK_OPACITY_SAMPLER),
        )
        expect(section).to_have_count(0)
        # Past the first fold's end, where its handover would crossfade the peek on a card already drawn closed.
        page.wait_for_timeout(800)
        frames = page.evaluate("window.sampling = false, window.frames")
        after = [f for f in frames if not f["panel"]]
        assert len(after) > 20, frames
        assert all(f["opacity"] == 1 and not f["hidden"] for f in after), [f for f in after if f["opacity"] != 1 or f["hidden"]]
        peek = page.locator('section[data-part="running"] li[data-colour] pre.peek')
        assert peek.evaluate("el => !el.hidden && !el.hasAttribute('style') && !el.hasAttribute('data-fold')")
        page.close()


def test_a_move_whose_answer_comes_after_the_fold_ends_finds_the_card_open_again_and_draws_from_there(harness):
    root, _ = shade_fixture(harness, "fold-overtaken")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    page.locator('section[data-part="running"] a[aria-label="Open Child log"]').click()
    section = page.locator(SHADE_SECTION)
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    settled(page, STYLE_GONE)

    page.locator(f"{SHADE_SECTION} a.close").click()
    page.wait_for_timeout(80)
    held = []
    page.route(re.compile(r"/api/v0/history\?.*failed=1"), lambda route: held.append(route))
    # A move that closes the card and whose answer is not yet held, so it is awaited past the end of the fold: the
    # filter's link keeps the open Child, so it is given an address without it.
    page.evaluate(
        """() => {
      const link = [...document.querySelectorAll('a')].find((a) => a.textContent === 'failures only');
      link.setAttribute('href', '/?failed=1');
      link.click();
    }"""
    )
    wait_for_held(page, held, 1)
    # The first fold ends overtaken and is undone: the card is open again, whole, its peek still hidden.
    page.wait_for_timeout(600)
    expect(section).to_have_count(1)
    assert section.evaluate("el => !el.hasAttribute('style') && !el.hasAttribute('data-fold')")
    expect(section).to_be_visible()
    peek = page.locator('section[data-part="running"] li[data-colour] pre.peek')
    expect(peek).to_be_hidden()

    for route in held:
        route.continue_()
    expect(section).to_have_count(0)
    expect(peek).to_be_visible()
    expect(page).to_have_url(url + "/?failed=1")


def test_leaving_the_ledger_with_a_child_open_runs_no_transition(harness):
    root, _ = shade_fixture(harness, "shade-leave")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    page.locator('section[data-part="running"] a[aria-label="Open Child log"]').click()
    section = page.locator(SHADE_SECTION)
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    settled(page, STYLE_GONE)

    page.evaluate(RECORD_SHADES)
    page.locator("header nav").get_by_role("link", name="Events", exact=True).click()
    expect(page).to_have_url(url + "/events")
    expect(section).to_have_count(0)
    page.wait_for_timeout(500)

    assert page.evaluate("window.shades") == []


def test_a_refresh_with_the_ledgers_child_still_open_runs_no_transition(harness):
    root, log = shade_fixture(harness, "shade-refresh")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    page.locator('section[data-part="running"] a[aria-label="Open Child log"]').click()
    section = page.locator(SHADE_SECTION)
    expect(section).to_have_count(1)
    settled(page, STYLE_GONE)
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")

    page.evaluate(RECORD_SHADES)
    with log.open("a") as appended:
        appended.write("a later line\n")
    expect(section.locator("pre[data-log]")).to_contain_text("a later line", timeout=10_000)
    # A shade would start on the frame after the swap.
    page.wait_for_timeout(500)

    assert page.evaluate("window.shades") == []
    expect(section).to_have_count(1)


def test_loading_the_ledger_with_a_child_open_runs_no_transition(harness):
    root, _ = shade_fixture(harness, "shade-load")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.add_init_script(f"({RECORD_SHADES})()")
    page.goto(url + "/?open=demo-1")
    section = page.locator(SHADE_SECTION)
    expect(section).to_have_count(1)
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    page.wait_for_timeout(500)

    assert page.evaluate("window.shades") == []
    assert section.evaluate("el => el.getAttribute('style')") is None


def test_with_reduced_motion_emulated_opening_and_closing_a_child_on_the_ledger_runs_no_transition(harness):
    root, _ = shade_fixture(harness, "shade-reduced")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=True)
    page.goto(url + "/")
    link = page.locator('section[data-part="running"] a[aria-label="Open Child log"]')
    expect(link).to_have_count(1)

    page.evaluate(RECORD_SHADES)
    link.click()
    section = page.locator(SHADE_SECTION)
    expect(section).to_have_count(1)
    expect(section.locator("pre[data-log]")).to_contain_text("line 39")
    page.wait_for_timeout(500)

    assert page.evaluate("window.shades") == []
    assert section.evaluate("el => el.getAttribute('style')") is None
    assert not section.evaluate("el => el.hasAttribute('data-grow')")

    page.locator(f"{SHADE_SECTION} a.close").click()
    expect(section).to_have_count(0)
    page.wait_for_timeout(500)
    assert page.evaluate("window.shades") == []


def test_loading_the_ledger_with_open_draws_the_logs_in_the_first_frame_without_asking_for_the_child(harness):
    root, _ = open_log_fixture(harness, "ledger-open-first-frame")
    url = harness.serve(root)
    page = harness.page(width=800)
    # Whether the open log's Panel is already in the running section the first time that is in the document; the log's
    # own text comes by its own request, after.
    page.add_init_script(
        """
        new MutationObserver((_, observer) => {
            const running = document.querySelector('section[data-part="running"]');
            if (!running) return;
            observer.disconnect();
            window.__first_running = running.querySelector(
                'li section[data-part="open-child"] pre[data-log]'
            ) !== null;
        }).observe(document, { childList: true, subtree: true });
        """
    )
    asked = []

    def note(request):
        for kind, part in (("live", "/api/v0/live"), ("child", "/api/v0/children/")):
            if part in request.url:
                asked.append(kind)

    page.on("request", note)
    page.goto(url + "/?open=demo-1")
    expect(page.locator('section[data-part="running"] li section[data-part="open-child"] pre[data-log]')).to_contain_text(
        "first line"
    )
    settled(page, "window.__first_running !== undefined")
    first = page.evaluate("window.__first_running")
    assert first is True, "the open log was not in the first frame of the running section"
    # Rounds are sequential, so the first round's Child ask, which must not happen, would come before the second Live
    # request; the 5 s refresh can only come in a later round, however slow the runner.
    settled(
        page,
        "performance.getEntriesByType('resource').filter((e) => e.name.includes('/api/v0/live')).length >= 2",
        seconds=30,
    )
    second = [i for i, kind in enumerate(asked) if kind == "live"][1]
    assert "child" not in asked[:second], asked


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
    settled(page, "window.__first_frame !== undefined")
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


def test_the_nav_links_carry_neither_look_nor_theme(harness):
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
    # Every page is the app's and reads the choice from storage, so no link carries it.
    assert nav_hrefs() == ["/", "/projects", "/events"], nav_hrefs()

    menu.get_by_role("link", name="Dracula").click()
    assert nav_hrefs() == ["/", "/projects", "/events"], nav_hrefs()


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

    off = harness.serve(root)
    page.goto(off + "/projects")
    expect(demo).to_be_visible()
    expect(page.get_by_role("button", name="Check for work now", exact=True)).to_have_count(0)


def running_katabatic(root):
    """Holds the State root's lock like Katabatic, so the Dashboard sees it running while the returned file is open."""
    lock = (root.path / "katabatic.lock").open("w")
    fcntl.lockf(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    return lock


def answer_request(root, id, answer, kind="check-now", target="demo", **fields):
    """Records Katabatic's answer to the Request `id`, as it writes it to the Events database: `answer` is
    request-accepted or request-refused, `kind` and `target` are the Request's (a Project's name, or a Child's id
    for abort), and `fields` (such as reason) are the event's own."""
    line = {
        "schema": 1, "event": answer, "at": "2026-01-02T03:05:00Z", "request": id,
        "kind": kind, "target": target, "origin": {"via": "dashboard", "user": None}, **fields,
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

    # Enter in the length's input pauses. Once paused the input is gone, and focus is on the button, which is Resume.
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


def keep_the_events_feed_clear_of_the_marker(page, height=1500):
    """Makes each Events row `height` px tall, so a first page of a few rows still ends well below the window: the
    feed loads older events when its end comes within 400 px of the view, which a short page of rows always does."""
    page.add_init_script(
        "const sheet = new CSSStyleSheet();"
        f"sheet.replaceSync('section[data-part=\"events\"] li.event {{ min-height: {height}px }}');"
        "document.adoptedStyleSheets = [sheet];"
    )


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


def test_following_a_filter_moves_the_events_page_without_a_reload(harness):
    root = harness.state_root("events-moves")
    box_built(root, child_id(1), "2026-01-02T10:00:00Z")
    box_built(root, child_id(2), "2026-01-02T11:00:00Z")
    box_built(root, child_id(3), "2026-01-02T12:00:00Z")
    box_built(root, child_id(4), "2026-01-02T13:00:00Z", project="another-project")
    url = harness.serve(root)
    page = harness.page(width=800)
    keep_the_events_feed_clear_of_the_marker(page)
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


def seeded_events(root, count):
    """`count` box-built events numbered 1 to N, each a minute after the one before; the newest is listed first."""
    start = datetime(2026, 1, 2, 10, 0, tzinfo=timezone.utc)
    for number in range(1, count + 1):
        box_built(root, child_id(number), (start + timedelta(minutes=number)).strftime("%Y-%m-%dT%H:%M:%SZ"))


def events_asks(page):
    """The addresses the page asks of the Events list, in order."""
    asks = []
    page.on("request", lambda request: "/api/v0/events" in request.url and asks.append(request.url))
    return asks


def older_event_asks(asks):
    return [url for url in asks if re.search(r"[?&](before|through)=", url)]


def events_page_at(harness, name, count, query="size=20"):
    """The Events page over `count` events, in a short window, with its first page drawn and nothing older asked."""
    root = harness.state_root(name)
    seeded_events(root, count)
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 200})
    asks = events_asks(page)
    page.goto(url + f"/events?{query}")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(int(re.search(r"size=(\d+)", query).group(1)))
    page.wait_for_timeout(500)
    assert older_event_asks(asks) == [], "the first page was short of the window, so an older one was asked at once"
    return root, url, page, rows, asks


def scroll_to_the_end(page):
    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")


def test_scrolling_to_the_end_of_the_events_feed_loads_older_events_in_place(harness):
    root, url, page, rows, asks = events_page_at(harness, "events-older", 60)
    assert event_stamps(page)[0] == "2026-01-02T11:00:00Z"
    expect(page.get_by_role("link", name="Older", exact=True)).to_have_count(0)
    page.evaluate("window.__marker = 'same document'")
    entries = page.evaluate("history.length")

    scroll_to_the_end(page)
    expect(rows).to_have_count(40)
    stamps = event_stamps(page)
    assert stamps == sorted(stamps, reverse=True) and len(set(stamps)) == 40, stamps
    assert stamps[0] == "2026-01-02T11:00:00Z" and stamps[-1] == "2026-01-02T10:21:00Z", stamps
    expect(page).to_have_url(url + f"/events?size=20&through={child_id(21)}")
    assert page.evaluate("history.length") == entries, "a load added a history entry"
    assert page.evaluate("window.__marker") == "same document", "the page was loaded again"
    expect(page.get_by_role("link", name="Older", exact=True)).to_have_count(0)
    # The poller asks for the cursor, then runs `through` the last event of what it got.
    asked = older_event_asks(asks)
    assert [re.search(r"[?&](before|through)=", ask).group(1) for ask in asked] == ["before", "through"], asked


def test_loaded_events_survive_a_live_update_a_reload_and_back_then_forward(harness):
    root, url, page, rows, asks = events_page_at(harness, "events-older-survive", 60)
    scroll_to_the_end(page)
    expect(rows).to_have_count(40)
    through = url + f"/events?size=20&through={child_id(21)}"
    expect(page).to_have_url(through)
    page.evaluate("window.__marker = 'same document'")

    box_built(root, child_id(61), "2026-01-02T12:00:00Z")
    expect(rows).to_have_count(41, timeout=10_000)
    stamps = event_stamps(page)
    assert stamps[0] == "2026-01-02T12:00:00Z" and stamps[-1] == "2026-01-02T10:21:00Z", stamps
    assert page.url == through, page.url
    assert page.evaluate("window.__marker") == "same document", "the page was loaded again"

    page.reload()
    feed_has_come(page)
    expect(rows).to_have_count(41)
    assert page.url == through, page.url
    assert event_stamps(page)[-1] == "2026-01-02T10:21:00Z"

    page.locator("header nav").get_by_role("link", name="Projects", exact=True).click()
    page.wait_for_url(url + "/projects")
    page.go_back()
    expect(rows).to_have_count(41)
    assert page.url == through, page.url
    assert event_stamps(page)[-1] == "2026-01-02T10:21:00Z"
    page.go_forward()
    page.wait_for_url(url + "/projects")
    page.go_back()
    expect(rows).to_have_count(41)
    assert page.url == through, page.url


def test_a_filter_link_on_a_deeper_events_feed_starts_from_the_newest(harness):
    root, url, page, rows, asks = events_page_at(harness, "events-older-filter", 60)
    scroll_to_the_end(page)
    expect(rows).to_have_count(40)
    expect(page).to_have_url(url + f"/events?size=20&through={child_id(21)}")
    page.evaluate("window.__marker = 'same document'")

    filters = page.locator('main nav[aria-label="Filter events"]')
    filters.get_by_role("link", name="demo", exact=True).click()
    expect(filters.get_by_role("link", name="demo", exact=True)).to_have_attribute("aria-current", "true")
    expect(rows).to_have_count(20)
    assert page.url == url + "/events?size=20&project=demo", page.url
    assert event_stamps(page)[0] == "2026-01-02T11:00:00Z"
    assert page.evaluate("window.__marker") == "same document", "the page was loaded again"
    assert not any("through=" in ask for ask in asks[-1:]), asks[-1:]


def test_the_end_of_the_events_feed_says_no_older_events_and_asks_no_more(harness):
    root, url, page, rows, asks = events_page_at(harness, "events-older-end", 45)
    events_section = page.locator('section[data-part="events"]')
    expect(events_section.locator("[data-load-older]")).to_have_count(1)
    scroll_to_the_end(page)
    expect(rows).to_have_count(40)
    scroll_to_the_end(page)
    expect(rows).to_have_count(45)
    expect(events_section).to_contain_text("No older events.")
    expect(events_section.locator("[data-load-older]")).to_have_count(0)

    settled = len(older_event_asks(asks))
    page.evaluate("scrollTo(0, 0)")
    scroll_to_the_end(page)
    page.wait_for_timeout(2500)
    assert len(older_event_asks(asks)) == settled, older_event_asks(asks)[settled:]
    expect(rows).to_have_count(45)


def test_an_events_feed_that_reaches_its_cap_says_so_and_asks_no_more(harness):
    root, url, page, rows, asks = events_page_at(harness, "events-older-cap", 1001, "size=1000")
    events_section = page.locator('section[data-part="events"]')
    expect(events_section.locator("p[data-capped]")).to_have_count(0)
    # One event is behind the first page, so its load is the one that reaches the cap. That load answers and redraws
    # all 1000 rows, which outlasts the default wait on a loaded runner.
    scroll_to_the_end(page)
    expect(events_section.locator("p[data-capped]")).to_have_text(
        "Events shows at most 1000 events at once.", timeout=20_000
    )
    expect(events_section).not_to_contain_text("No older events.")
    expect(events_section.locator("[data-load-older]")).to_have_count(0)
    expect(page.locator('[aria-live="polite"]')).to_have_text("Events shows at most 1000 events at once.")

    settled = len(older_event_asks(asks))
    page.evaluate("scrollTo(0, 0)")
    scroll_to_the_end(page)
    page.wait_for_timeout(2500)
    assert len(older_event_asks(asks)) == settled, older_event_asks(asks)[settled:]
    expect(rows).to_have_count(1000)


def test_an_older_events_load_is_announced_politely_outside_the_app(harness):
    # (events seeded, events said to be loaded). The last load is far enough from the end that the next does not
    # follow at once, so only the count is said.
    for name, count, said in (
        ("events-announce-one", 21, "Loaded 1 older event. No older events."),
        ("events-announce-many", 23, "Loaded 3 older events. No older events."),
        ("events-announce-more", 60, "Loaded 20 older events."),
    ):
        root, url, page, rows, asks = events_page_at(harness, name, count)
        region = page.locator('[aria-live="polite"]')
        expect(region).to_have_count(1)
        expect(region).to_have_text("")
        assert region.evaluate("el => el.parentElement === document.body && !el.closest('#app')")

        scroll_to_the_end(page)
        expect(rows).to_have_count(min(count, 40))
        expect(region).to_have_text(said)
        expect(region).to_have_class("visually-hidden")
        page.wait_for_timeout(500)
        expect(rows).to_have_count(min(count, 40))
        expect(region).to_have_text(said)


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
    keep_the_events_feed_clear_of_the_marker(page)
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
    keep_the_events_feed_clear_of_the_marker(page)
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

    # The first row read 14:00 before the fresh copy came too; the second row is the one it changes.
    expect(rows.nth(1).locator("time")).to_have_attribute("datetime", "2026-01-02T13:00:00Z")
    assert event_stamps(page) == ["2026-01-02T14:00:00Z", "2026-01-02T13:00:00Z"]
    expect(link).not_to_have_attribute("aria-current", "true")
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_back_restores_the_scroll_position_the_events_page_was_left_at(harness):
    root = harness.state_root("events-back-scroll")
    for n in range(1, 15):
        box_built(
            root, child_id(n), f"2026-01-02T{10 + n // 60:02d}:{n % 60:02d}:00Z",
            project="another-project" if n <= 4 else "demo",
        )
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 300})
    keep_the_events_feed_clear_of_the_marker(page, height=600)
    page.goto(url + "/events?size=10")
    feed_has_come(page)
    rows = page.locator('section[data-part="events"] li.event')
    expect(rows).to_have_count(10)
    page.evaluate("window.__marker = 'same document'")
    # Far enough down to be past the few rows the filtered page has, yet well short of the end of this one.
    page.evaluate("scrollTo(0, 3000)")
    left_at = page.evaluate("scrollY")
    assert left_at == 3000, left_at

    # Clicked by script, as the link is at the top and a click by hand would scroll there first.
    page.locator('main nav[aria-label="Filter events"]').get_by_role("link", name="another-project", exact=True).evaluate(
        "link => link.click()"
    )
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
    keep_the_events_feed_clear_of_the_marker(page)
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
    keep_the_events_feed_clear_of_the_marker(page, height=600)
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
    settled(page, "scrollY === 120")
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


def test_a_reloaded_events_page_returns_to_where_it_was_scrolled(harness):
    root = harness.state_root("events-reload-scroll")
    for n in range(1, 15):
        box_built(root, child_id(n), f"2026-01-02T10:{n:02d}:00Z")
    url = harness.serve(root)
    page = harness.page(width=800)
    page.set_viewport_size({"width": 800, "height": 300})
    keep_the_events_feed_clear_of_the_marker(page, height=600)
    page.goto(url + "/events?size=10")
    feed_has_come(page)
    expect(page.locator('section[data-part="events"] li.event')).to_have_count(10)
    page.evaluate("scrollTo(0, 3000)")
    left_at = page.evaluate("scrollY")
    assert left_at == 3000, left_at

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
    keep_the_events_feed_clear_of_the_marker(page)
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
    keep_the_events_feed_clear_of_the_marker(page)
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
        keep_the_events_feed_clear_of_the_marker(page)
        page.goto(url + "/events?size=1")
        feed_has_come(page)
        held = hold_list_requests(page)
        page.locator('main nav[aria-label="Filter events"]').get_by_role("link", name="demo", exact=True).click()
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
    keep_the_events_feed_clear_of_the_marker(page)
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

    tab_until(page, named("All"))
    page.keyboard.press("Enter")
    expect(page.locator('main nav[aria-label="Filter events"] a[aria-current="true"]')).to_have_text("All")
    assert page.evaluate("document.activeElement.localName") == "h1"
    assert page.url == url + "/events?size=2", page.url
    assert page.evaluate("window.__marker") == "same document", "the page reloaded"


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
    settled(page, "location.search === ''")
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


# The header's controls: nav links, the theme control and the Look menu's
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
    # Three nav links, the Look summary, and the theme control's `p` and its link or image.
    least_controls = 6
    for root in (with_status, without_status):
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

    # By position: demo-1 stays the first running card and demo-3, the latest to end, the first row.
    card = 'section[data-part="running"] li:first-child'
    row = 'section[data-part="history"] li:first-child'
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
    expect(page.locator('section[data-part="running"] li')).to_have_count(1, timeout=10_000)
    expect(page.locator('section[data-part="history"] li')).to_have_count(3)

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

    cards = page.locator('section[data-part="running"] li')
    marks = "els => els.map((el) => el.mark)"
    expect(cards).to_have_count(2)
    page.evaluate(
        """() => document.querySelectorAll('section[data-part="running"] li')
            .forEach((el, at) => { el.mark = ['demo-1', 'demo-3'][at]; })"""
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
    assert cards.evaluate_all(marks) == ["demo-1", None, "demo-3"]

    # demo-1 finishes; the two cards left are the same elements.
    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:45:00Z", outcome="complete")
    root.write_status(
        size=3, busy={1: ("demo", 2), 2: ("demo", 3)}, children=[entries[2], entries[3]]
    )
    expect(cards).to_have_count(2, timeout=10_000)
    assert cards.evaluate_all(marks) == [None, "demo-3"]


def test_a_slot_taken_and_freed_updates_only_that_slots_card(harness):
    root = harness.state_root("slots-keyed")
    root.write_status(size=3)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    cards = page.locator('section[data-part="slots"] li')
    marks = "els => els.map((el) => el.mark)"
    expect(cards).to_have_count(3)
    mark_all = """() => document.querySelectorAll('section[data-part="slots"] li')
        .forEach((el, at) => { el.mark = String(at); })"""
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
    # The app patches a Slot's card in place, so each card stays the same element.
    assert marked == ["0", "1", "2"], marked

    root.write_status(size=3)
    expect(cards.nth(1)).to_contain_text("free", timeout=10_000)
    assert slots.get_attribute("style") == idle, (idle, slots.get_attribute("style"))
    marked = cards.evaluate_all(marks)
    assert marked == ["0", "1", "2"], marked


SLOT_FRAMES = """() => {
  window.frames = [];
  window.sampling = true;
  const box = (el) => {
    const r = el.getBoundingClientRect();
    return [r.left, r.top, r.width, r.height];
  };
  const sample = () => {
    const cards = [...document.querySelectorAll('section[data-part="slots"] li')];
    const copy = document.querySelector('section[data-part="slots"] [data-fade="out"]');
    window.frames.push({
      t: performance.now(),
      boxes: cards.map(box),
      busy: cards[0].hasAttribute('data-colour'),
      opacity: Number(getComputedStyle(cards[0]).opacity),
      font: getComputedStyle(cards[0]).fontSize,
      copy: copy === null ? null : {
        opacity: Number(getComputedStyle(copy).opacity),
        box: box(copy),
        font: getComputedStyle(copy).fontSize,
        inner: copy.firstElementChild === null ? null : getComputedStyle(copy.firstElementChild).fontSize,
        hidden: copy.getAttribute('aria-hidden'),
        inert: copy.inert,
        events: getComputedStyle(copy).pointerEvents,
        li: copy.localName === 'li',
      },
    });
    if (window.sampling) requestAnimationFrame(sample);
  };
  sample();
}"""


def assert_a_slot_card_fades_in_place(frames, copies):
    """Every frame, before the swap too, has the changing Slot's card and its neighbour at one box, and the copy sits on
    the card at the card's text size."""
    assert len({tuple(map(tuple, f["boxes"])) for f in frames}) == 1, [f["boxes"] for f in frames[:1] + frames[-1:]]
    assert copies, "no outgoing copy was ever drawn"
    assert copies[0]["copy"]["opacity"] > 0.5, copies[0]
    assert copies[-1]["copy"]["opacity"] < copies[0]["copy"]["opacity"], (copies[0], copies[-1])
    for f in copies:
        copy = f["copy"]
        assert (copy["hidden"], copy["inert"], copy["events"], copy["li"]) == ("true", True, "none", False), copy
        assert copy["box"] == f["boxes"][0], f
        assert copy["font"] == f["font"], f
        assert copy["inner"] in (None, f["font"]), f
    assert frames[-1]["copy"] is None


def assert_a_slot_card_fades_in(shown):
    """The frames of the incoming card: it starts faint, rises to whole within the fade and never dips."""
    assert shown[0]["opacity"] < 0.5, shown[0]
    assert shown[-1]["opacity"] == 1, shown[-1]
    risen = next(f for f in shown if f["opacity"] >= 0.99)
    assert 60 <= risen["t"] - shown[0]["t"] <= 600, (shown[0], risen)
    assert [f["opacity"] for f in shown] == sorted(f["opacity"] for f in shown)


def test_a_slot_card_crossfades_in_place_as_a_child_takes_its_slot(harness):
    root = harness.state_root("slot-fade-in")
    # A busy neighbour in the row from the start: a lone busy card is taller than a free one and grows every row,
    # which has nothing to do with the fade.
    root.write_status(size=2, busy={1: ("demo", 2)})
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    cards = page.locator('section[data-part="slots"] li')
    expect(cards).to_have_count(2)
    expect(cards.nth(0)).to_contain_text("free")
    page.evaluate(SLOT_FRAMES)

    root.write_status(size=2, busy={0: ("demo", 1), 1: ("demo", 2)})
    expect(cards.nth(0)).not_to_contain_text("free", timeout=10_000)
    page.wait_for_timeout(700)
    frames = page.evaluate("window.sampling = false, window.frames")

    assert_a_slot_card_fades_in([f for f in frames if f["busy"]])
    # The old card is a copy over the new one: it starts whole, fades out, takes no clicks and is hidden.
    assert_a_slot_card_fades_in_place(frames, [f for f in frames if f["copy"] is not None])
    assert page.locator('section[data-part="slots"] [data-fade]').count() == 0
    assert page.locator('section[data-part="slots"] > *').count() == 2  # the heading and the list

    # Freed again, the copy is the busy card.
    page.evaluate(SLOT_FRAMES)
    root.write_status(size=2, busy={1: ("demo", 2)})
    expect(cards.nth(0)).to_contain_text("free", timeout=10_000)
    page.wait_for_timeout(700)
    frames = page.evaluate("window.sampling = false, window.frames")
    assert_a_slot_card_fades_in([f for f in frames if not f["busy"]])
    copies = [f for f in frames if f["copy"] is not None]
    assert copies and copies[0]["copy"]["inner"] is not None, copies[:1]
    assert_a_slot_card_fades_in_place(frames, copies)


def slot_fades(page):
    return sorted(f["name"] for f in fades(page) if f["part"] == "slots")


def test_only_a_change_of_holder_fades_a_slot_card_and_the_first_draw_does_not(harness):
    root = harness.state_root("slot-fade-holder")
    held = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T03:00:00Z"}
    running_child(root)
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[held])
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    record_fades(page)
    page.goto(url + "/")
    card = page.locator('section[data-part="slots"] li').first
    expect(card).to_contain_text("claiming")
    page.wait_for_timeout(300)
    assert slot_fades(page) == [], "the first draw faded"

    # The work line moves on, the holder does not: changed in place.
    running = dict(held, issue="201", kind="work")
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    expect(card).to_contain_text("#201", timeout=10_000)
    page.wait_for_timeout(300)
    assert slot_fades(page) == [], "an update in place faded"

    # Child A to Child B in one refresh crosses over.
    root.events.execute("UPDATE children SET state = 'ended' WHERE id = 'demo-1'")
    running_child(root, id="demo-2", number=2)
    second = dict(running, child=2, issue="202")
    root.write_status(size=2, busy={0: ("demo", 2)}, children=[second])
    expect(card).to_contain_text("#202", timeout=10_000)
    page.wait_for_timeout(500)
    assert slot_fades(page) == ["fade-in", "fade-out"], slot_fades(page)

    # Freeing the Slot crosses over too.
    root.write_status(size=2)
    expect(card).to_contain_text("free", timeout=10_000)
    page.wait_for_timeout(500)
    assert slot_fades(page) == ["fade-in", "fade-in", "fade-out", "fade-out"], slot_fades(page)
    assert page.locator('section[data-part="slots"] [data-fade]').count() == 0


def test_a_security_child_shows_its_source_in_the_live_view_and_the_ledger(harness):
    root = harness.state_root("security-source")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="security", slot=0, state="running",
        started_at="2026-01-02T03:00:00Z", source="dependabot",
    )
    root.insert_child(
        id="demo-2", number=2, project="demo", kind="security", slot=1, state="ended",
        started_at="2026-01-02T01:00:00Z", ended_at="2026-01-02T01:30:00Z", outcome="complete",
        source="dependabot", note="filed 3 findings",
    )
    running = {
        "slot": 0, "project": "demo", "child": 1, "kind": "security", "source": "dependabot",
        "started": "2026-01-02T03:00:00Z",
    }
    root.write_status(size=2, busy={0: ("demo", 1)}, children=[running])
    url = harness.serve(root)
    page = harness.page(width=800)
    page.goto(url + "/")

    slot = page.locator('section[data-part="slots"] li').first
    expect(slot).to_contain_text("dependabot", timeout=10_000)
    expect(slot).not_to_contain_text("claiming")
    card = page.locator('section[data-part="running"] li')
    expect(card).to_contain_text("dependabot")
    expect(card).not_to_contain_text("claiming")
    row = page.locator('section[data-part="history"] li')
    expect(row).to_contain_text("dependabot")
    expect(row).to_contain_text("filed 3 findings")
    expect(row).not_to_contain_text("no claim")


def test_a_slot_change_made_while_another_page_is_on_show_does_not_fade_on_return(harness):
    root = harness.state_root("slot-fade-return")
    root.write_status(size=2)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False)
    record_fades(page)
    page.goto(url + "/")
    expect(page.locator('section[data-part="slots"] li')).to_have_count(2)
    page.locator("header nav a[href=\"/events\"]").click()
    expect(page.locator('section[data-part="slots"]')).to_have_count(0)
    root.write_status(size=2, busy={0: ("demo", 1)})
    page.wait_for_timeout(3000)
    page.locator("header nav a[href=\"/\"]").click()
    expect(page.locator('section[data-part="slots"] li').first).to_contain_text("claiming", timeout=10_000)
    page.wait_for_timeout(400)
    assert slot_fades(page) == [], slot_fades(page)


def test_with_reduced_motion_a_slot_card_swaps_at_once_and_leaves_no_copy(harness):
    root = harness.state_root("slot-fade-reduced")
    root.write_status(size=2)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=True)
    page.goto(url + "/")
    cards = page.locator('section[data-part="slots"] li')
    expect(cards).to_have_count(2)
    page.evaluate(SLOT_FRAMES)
    root.write_status(size=2, busy={0: ("demo", 1)})
    expect(cards.nth(0)).not_to_contain_text("free", timeout=10_000)
    page.wait_for_timeout(400)
    frames = page.evaluate("window.sampling = false, window.frames")
    busy = [f for f in frames if f["busy"]]
    assert {f["opacity"] for f in busy} == {1}, busy[0]
    assert all(f["copy"] is None for f in frames), next(f for f in frames if f["copy"] is not None)
    settled(page, "document.querySelector('section[data-part=\"slots\"] [data-fade]') === null", 2)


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


def slow_leaves(page):
    """Slows a Running card's leave to 4 s. A constructed sheet: the page's CSP refuses an inline style element."""
    page.evaluate(
        """() => {
            const sheet = new CSSStyleSheet();
            sheet.replaceSync('li[data-fade="out"] { animation-duration: 4s !important; }');
            document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
        }"""
    )


def sample_cards(page):
    """Records, on every frame from before the page's own scripts run, each running card's key, box and
    opacity in `window.__frames`. A slide lasts 200 ms, so only a per-frame record can tell a smooth one
    from a step."""
    page.add_init_script(
        """
        window.__frames = [];
        window.__sentences = [];
        const sample = () => {
            const list = document.querySelector('section[data-part="running"] > ul');
            window.__sentences.push(document.querySelector('section[data-part="running"] > p') !== null);
            window.__frames.push(list === null ? [] : [...list.children].map((li) => {
                const box = li.getBoundingClientRect();
                const style = getComputedStyle(li);
                return {
                    key: li.dataset.key, top: box.top, height: box.height, text: li.textContent,
                    opacity: parseFloat(style.opacity), margin: parseFloat(style.marginBottom),
                    gap: parseFloat(getComputedStyle(list).rowGap),
                };
            }));
            requestAnimationFrame(sample);
        };
        requestAnimationFrame(sample);
        """
    )


def running_frames(page):
    return page.evaluate("window.__frames")


def running_sentences(page):
    """Whether the Running section held its "nothing running" sentence, frame by frame alongside `running_frames`."""
    return page.evaluate("window.__sentences")


def test_a_running_card_arriving_in_a_live_refresh_fades_in_and_slides_its_space_open(harness):
    root = harness.state_root("running-arrives")
    started = "2026-01-02T0{}:00:00Z"
    entries = {
        n: {"slot": n - 1, "project": "demo", "child": n, "started": started.format(n)}
        for n in (1, 2, 3)
    }
    for number in (1, 2, 3):
        root.insert_child(
            id=f"demo-{number}", number=number, project="demo", kind="issue", slot=number - 1,
            state="running", started_at=started.format(number),
        )
    root.write_status(
        size=3, busy={0: ("demo", 1), 2: ("demo", 3)}, children=[entries[1], entries[3]]
    )
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    sample_cards(page)
    record_fades(page)
    page.goto(url + "/")
    cards = page.locator('section[data-part="running"] > ul > li')
    expect(cards).to_have_count(2)

    # demo-2 started between the others, so its card lands between them: demo-3 is below it.
    root.write_status(
        size=3, busy={0: ("demo", 1), 1: ("demo", 2), 2: ("demo", 3)},
        children=[entries[1], entries[2], entries[3]],
    )
    expect(cards).to_have_count(3, timeout=10_000)
    page.wait_for_timeout(600)

    frames = running_frames(page)
    at = lambda frame, key: next((c for c in frame if c["key"] == key), None)
    mine = [(f, at(f, "demo-2")) for f in frames if at(f, "demo-2") is not None]
    assert len(mine) >= 5, f"{len(mine)} frames with the arriving card"
    opacities = [c["opacity"] for _, c in mine]
    heights = [c["height"] for _, c in mine]
    assert opacities[0] < 0.5 and opacities[-1] == 1, opacities
    assert opacities == sorted(opacities) and any(0 < o < 1 for o in opacities), opacities
    assert heights[0] < 0.4 * heights[-1] and heights == sorted(heights), heights

    # The card below is carried down by the arriving card's whole outer size, frame by frame.
    before = next(f for f in frames if len(f) == 2)
    base = at(before, "demo-3")["top"] - at(before, "demo-1")["top"]
    steps = []
    for frame, card in mine:
        moved = at(frame, "demo-3")["top"] - at(frame, "demo-1")["top"] - base
        outer = card["height"] + card["margin"] + card["gap"]
        assert abs(moved - outer) <= 1, (moved, outer)
        steps.append(moved)
    total = steps[-1]
    assert total > 20, total
    assert steps[0] < 0.4 * total, steps
    assert max(b - a for a, b in zip(steps, steps[1:])) < 0.5 * total, steps

    seen = sorted((f["key"], f["name"]) for f in fades(page) if f["part"] == "running")
    assert seen == [("demo-2", "card-open"), ("demo-2", "fade-in")], seen


def running_children(root, numbers):
    """Running Children `numbers` on Slots of the same number less one, each started at the hour of its number."""
    started = "2026-01-02T0{}:00:00Z"
    entries = [
        {"slot": n - 1, "project": "demo", "child": n, "started": started.format(n)} for n in numbers
    ]
    for n in numbers:
        root.insert_child(
            id=f"demo-{n}", number=n, project="demo", kind="issue", slot=n - 1, state="running",
            started_at=started.format(n),
        )
    root.write_status(size=4, busy={n - 1: ("demo", n) for n in numbers}, children=entries)
    return entries


def test_running_cards_drawn_on_load_and_on_coming_back_from_events_do_not_fade_or_slide(harness):
    root = harness.state_root("running-still")
    running_children(root, (1, 2))
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    sample_cards(page)
    record_fades(page)
    page.goto(url + "/")
    cards = page.locator('section[data-part="running"] > ul > li')
    expect(cards).to_have_count(2)

    page.locator("header nav").get_by_role("link", name="Events", exact=True).click()
    page.wait_for_url(url + "/events")
    expect(cards).to_have_count(0)
    page.go_back()
    expect(cards).to_have_count(2)
    page.wait_for_timeout(600)

    assert [f for f in fades(page) if f["part"] == "running"] == []
    drawn = [f for f in running_frames(page) if len(f) == 2]
    assert len(drawn) >= 5, len(drawn)
    assert all(
        c["opacity"] == 1 and c["margin"] == 0 and c["height"] == drawn[0][at]["height"]
        for f in drawn
        for at, c in enumerate(f)
    ), drawn


def test_a_running_card_that_only_updates_changes_in_place_without_a_fade_or_slide(harness):
    root = harness.state_root("running-updates")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T01:00:00Z", child_log=str(log),
    )
    root.insert_child(
        id="demo-2", number=2, project="demo", kind="issue", slot=1, state="running",
        started_at="2026-01-02T02:00:00Z",
    )
    entries = [
        {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z"},
        {"slot": 1, "project": "demo", "child": 2, "started": "2026-01-02T02:00:00Z"},
    ]
    busy = {0: ("demo", 1), 1: ("demo", 2)}
    root.write_status(size=2, busy=busy, children=entries)
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    sample_cards(page)
    record_fades(page)
    page.goto(url + "/")
    cards = page.locator('section[data-part="running"] > ul > li')
    peek = page.locator('section[data-part="running"] pre.peek')
    expect(peek).to_contain_text("first line")
    page.wait_for_timeout(2500)  # two of the page's own one-second draws

    # A refresh that brings the same cards with a newer status file, and a log that grew.
    root.write_status(size=2, busy=busy, children=entries, at="2026-01-02T03:04:35Z")
    with log.open("a") as appended:
        appended.write("second line\n")
    expect(peek).to_contain_text("second line", timeout=10_000)
    page.wait_for_timeout(600)

    expect(cards).to_have_count(2)
    assert [f for f in fades(page) if f["part"] == "running"] == []
    # The second card keeps its own box throughout: nothing opens or closes on it.
    heights = {f[1]["height"] for f in running_frames(page) if len(f) == 2}
    assert len(heights) == 1, heights
    assert all(c["opacity"] == 1 and c["margin"] == 0 for f in running_frames(page) for c in f)


def finish_middle_child(harness, name):
    """Three running Children, the page drawn, then the middle one's card's Child finishes in a live refresh."""
    root = harness.state_root(name)
    entries = running_children(root, (1, 2, 3))
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    sample_cards(page)
    record_fades(page)
    page.goto(url + "/")
    cards = page.locator('section[data-part="running"] > ul > li')
    expect(cards).to_have_count(3)
    root.end_child("demo-2", state="ended", ended_at="2026-01-02T03:30:00Z", outcome="complete")
    root.write_status(
        size=4, busy={0: ("demo", 1), 2: ("demo", 3)}, children=[entries[0], entries[2]]
    )
    return page, cards, url


def test_a_running_card_whose_child_finishes_fades_out_then_closes_its_space_and_is_removed(harness):
    page, cards, _ = finish_middle_child(harness, "running-leaves")
    expect(cards).to_have_count(2, timeout=10_000)
    page.wait_for_timeout(600)

    frames = running_frames(page)
    at = lambda frame, key: next((c for c in frame if c["key"] == key), None)
    mine = [(f, at(f, "demo-2")) for f in frames if at(f, "demo-2") is not None]
    assert len(mine) >= 10, f"{len(mine)} frames with the leaving card"
    opacities = [c["opacity"] for _, c in mine]
    heights = [c["height"] for _, c in mine]
    assert opacities[0] == 1 and opacities[-1] == 0, opacities
    assert opacities == sorted(opacities, reverse=True) and any(0 < o < 1 for o in opacities), opacities
    assert heights == sorted(heights, reverse=True) and heights[-1] < 0.1 * heights[0], heights
    # It fades in its place at the height it had; only once it is gone does its space begin to close.
    whole = heights[0]
    assert all(c["height"] == whole for _, c in mine if c["opacity"] > 0.05), heights
    assert any(0 < h < whole for h in heights), heights
    # What it last showed stays on it until it is removed.
    assert len({c["text"] for _, c in mine}) == 1, {c["text"] for _, c in mine}

    # The leaving card's whole outer size carries the card below up, and the frame that removes the card moves nothing.
    base = at(mine[0][0], "demo-3")["top"] - at(mine[0][0], "demo-1")["top"]
    steps = []
    for frame, card in mine:
        moved = at(frame, "demo-3")["top"] - at(frame, "demo-1")["top"] - base
        outer = card["height"] + card["margin"] + card["gap"]
        assert abs(moved + (whole + card["gap"] - outer)) <= 1, (moved, outer)
        steps.append(moved)
    total = -steps[-1]
    assert total > 20, total
    assert max(a - b for a, b in zip(steps, steps[1:])) < 0.5 * total, steps
    after = next(f for f in reversed(frames) if at(f, "demo-2") is None)
    # The last sampled frame can precede the close's end by one, so the removal may add about the ease-out's last step.
    last = abs(steps[-1] - steps[-2])
    assert abs(at(after, "demo-3")["top"] - at(after, "demo-1")["top"] - base + total) <= max(1, last) + 0.5

    seen = sorted((f["key"], f["name"]) for f in fades(page) if f["part"] == "running")
    assert seen == [("demo-2", "card-close"), ("demo-2", "fade-out")], seen


def test_the_last_running_card_fades_and_closes_before_the_nothing_running_sentence_takes_its_place(harness):
    root = harness.state_root("running-last")
    running_children(root, (1,))
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    sample_cards(page)
    page.goto(url + "/")
    cards = page.locator('section[data-part="running"] > ul > li')
    expect(cards).to_have_count(1)
    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:30:00Z", outcome="complete")
    root.write_status(size=4)
    sentence = page.locator('section[data-part="running"] > p')
    expect(sentence).to_have_count(1, timeout=10_000)
    page.wait_for_timeout(300)

    frames, sentences = running_frames(page), running_sentences(page)
    with_card = [f[0] for f in frames if f]
    assert len(with_card) >= 10, f"{len(with_card)} frames with the leaving card"
    opacities = [c["opacity"] for c in with_card]
    assert opacities[0] == 1 and opacities[-1] == 0, opacities
    assert any(0 < o < 1 for o in opacities), opacities
    assert with_card[-1]["height"] < 0.1 * with_card[0]["height"], with_card[-1]["height"]
    # The sentence is never drawn beside the card, and it is the first thing drawn once the card is gone.
    assert not any(s and f for f, s in zip(frames, sentences)), "the sentence stood beside the card"
    last_card = max(at for at, f in enumerate(frames) if f)
    assert sentences[last_card + 1], "a frame passed with neither the card nor the sentence"


def test_the_first_running_card_replaces_the_nothing_running_sentence_in_the_draw_it_arrives_in_and_fades_in(harness):
    root = harness.state_root("running-first")
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    sample_cards(page)
    record_fades(page)
    page.goto(url + "/")
    sentence = page.locator('section[data-part="running"] > p')
    expect(sentence).to_have_count(1)
    running_children(root, (1,))
    cards = page.locator('section[data-part="running"] > ul > li')
    expect(cards).to_have_count(1, timeout=10_000)
    page.wait_for_timeout(600)

    frames, sentences = running_frames(page), running_sentences(page)
    with_card = [f[0] for f in frames if f]
    assert len(with_card) >= 5, f"{len(with_card)} frames with the arriving card"
    opacities = [c["opacity"] for c in with_card]
    heights = [c["height"] for c in with_card]
    assert opacities[0] < 0.5 and opacities[-1] == 1, opacities
    assert opacities == sorted(opacities) and any(0 < o < 1 for o in opacities), opacities
    assert heights[0] < 0.4 * heights[-1] and heights == sorted(heights), heights
    # The sentence is gone in the first frame that has the card, and no frame has neither.
    first_card = min(at for at, f in enumerate(frames) if f)
    assert not any(sentences[first_card:]), "the sentence stood beside or after the card"
    assert sentences[first_card - 1], "a frame passed with neither the sentence nor the card"
    seen = sorted((f["key"], f["name"]) for f in fades(page) if f["part"] == "running")
    assert seen == [("demo-1", "card-open"), ("demo-1", "fade-in")], seen


def test_with_reduced_motion_running_cards_come_and_go_in_one_draw_and_so_does_the_sentence(harness):
    root = harness.state_root("running-reduced")
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=True)
    sample_cards(page)
    record_fades(page)
    page.goto(url + "/")
    sentence = page.locator('section[data-part="running"] > p')
    cards = page.locator('section[data-part="running"] > ul > li')
    expect(sentence).to_have_count(1)

    entries = running_children(root, (1, 2))
    expect(cards).to_have_count(2, timeout=10_000)
    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:30:00Z", outcome="complete")
    root.write_status(size=4, busy={1: ("demo", 2)}, children=[entries[1]])
    expect(cards).to_have_count(1, timeout=10_000)
    root.end_child("demo-2", state="ended", ended_at="2026-01-02T03:31:00Z", outcome="complete")
    root.write_status(size=4)
    expect(sentence).to_have_count(1, timeout=10_000)
    page.wait_for_timeout(600)

    drawn = [(f, s) for f, s in zip(running_frames(page), running_sentences(page)) if f or s]
    frames = [f for f, _ in drawn]
    # From the first draw, every frame holds the sentence or whole cards, and no card is part way drawn or leaving.
    assert all(s != bool(f) for f, s in drawn), "a frame had both or neither"
    assert all(c["opacity"] == 1 and c["margin"] == 0 for f in frames for c in f)
    assert {len(f) for f in frames} == {0, 1, 2}, {len(f) for f in frames}
    assert len({c["height"] for f in frames for c in f}) == 1, {c["height"] for f in frames for c in f}
    assert page.locator("section[data-part=running] [data-fade]").count() == 0
    assert [f for f in fades(page) if f["part"] == "running"] == []


def test_a_leaving_running_card_takes_no_clicks_and_is_hidden_from_assistive_technology(harness):
    root, log, url, lock = abortable_running_child(harness, "leave-inert")
    started = "2026-01-02T02:00:00Z"
    root.insert_child(
        id="demo-2", number=2, project="demo", kind="issue", slot=1, state="running", started_at=started
    )
    first = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z"}
    second = {"slot": 1, "project": "demo", "child": 2, "started": started}
    root.write_status(size=2, busy={0: ("demo", 1), 1: ("demo", 2)}, children=[first, second])
    page = harness.page(width=800, reduced_motion=False)
    posts = abort_posts(page)
    page.goto(url + "/")
    cards = page.locator('section[data-part="running"] > ul > li')
    expect(cards).to_have_count(2)
    # A leave takes 350 ms; slowed, there is time to try the card.
    slow_leaves(page)
    before = page.url
    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:30:00Z", outcome="complete")
    root.write_status(size=2, busy={1: ("demo", 2)}, children=[second])
    leaving = page.locator('section[data-part="running"] li[data-fade="out"]')
    expect(leaving).to_have_count(1, timeout=10_000)

    expect(leaving).to_have_attribute("inert", "")
    expect(leaving).to_have_attribute("aria-hidden", "true")
    assert leaving.get_by_role("link").count() == 0
    assert leaving.get_by_role("button", name="Abort", exact=True).count() == 0
    for target in (leaving.locator("button").first, leaving.locator("a.card-open"), leaving):
        box = target.bounding_box()
        page.mouse.click(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
    page.wait_for_timeout(300)
    assert page.url == before, page.url
    assert page.locator("dialog[open]").count() == 0
    assert page.locator('section[data-part="open-child"]').count() == 0
    assert posts == [], posts

    expect(cards).to_have_count(1, timeout=15_000)
    lock.close()


def test_a_running_card_whose_child_finishes_while_its_logs_are_open_goes_at_once_and_its_logs_move_to_history(harness):
    root = harness.state_root("leave-open")
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=1, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T01:00:00Z", child_log=str(log),
    )
    root.insert_child(
        id="demo-2", number=2, project="demo", kind="issue", slot=1, state="running",
        started_at="2026-01-02T02:00:00Z",
    )
    first = {"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z"}
    second = {"slot": 1, "project": "demo", "child": 2, "started": "2026-01-02T02:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 1), 1: ("demo", 2)}, children=[first, second])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    sample_cards(page)
    record_fades(page)
    page.goto(url + "/?open=demo-1")
    cards = page.locator('section[data-part="running"] > ul > li')
    expect(cards).to_have_count(2)
    expect(cards.first.locator('section[data-part="open-child"] pre[data-log]')).to_contain_text("first line")

    root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:30:00Z", outcome="complete")
    root.write_status(size=2, busy={1: ("demo", 2)}, children=[second])
    expect(cards).to_have_count(1, timeout=10_000)
    page.wait_for_timeout(600)

    assert [f for f in fades(page) if f["part"] == "running"] == []
    assert not any(c["key"] == "demo-1" and c["opacity"] < 1 for f in running_frames(page) for c in f)
    # The frame that drops the card draws no half-closed one: the list goes from two cards to one.
    counts = [len(f) for f in running_frames(page) if f]
    assert set(counts) == {1, 2} and counts == sorted(counts, reverse=True), counts
    moved = page.locator('section[data-part="history"] li section[data-part="open-child"]')
    expect(moved).to_have_count(1)
    expect(moved.locator("pre[data-log]")).to_contain_text("first line")


def test_a_child_that_comes_back_while_its_card_leaves_arrives_as_a_new_card(harness):
    root = harness.state_root("leave-returns")
    entries = running_children(root, (1, 2))
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    page.goto(url + "/")
    cards = page.locator('section[data-part="running"] > ul > li')
    expect(cards).to_have_count(2)
    slow_leaves(page)
    root.write_status(size=4, busy={1: ("demo", 2)}, children=[entries[1]])
    leaving = page.locator('section[data-part="running"] li[data-fade="out"]')
    expect(leaving).to_have_count(1, timeout=10_000)

    root.write_status(size=4, busy={0: ("demo", 1), 1: ("demo", 2)}, children=entries)
    expect(cards).to_have_count(3, timeout=10_000)
    assert sorted(c.get_attribute("data-key") for c in cards.all()) == ["demo-1", "demo-1", "demo-2"]
    # Still the one leaving card, inert, and the returned Child's card is live and stays so.
    expect(leaving).to_have_count(1)
    expect(leaving).to_have_attribute("inert", "")
    back = page.locator('section[data-part="running"] li[data-key="demo-1"]:not([inert])')
    expect(back).to_have_count(1)
    page.wait_for_timeout(1500)
    expect(back).to_have_count(1)
    expect(back).not_to_have_attribute("data-fade", "out")
    expect(leaving).to_have_count(1)


def test_running_cards_drawn_after_the_status_was_missing_neither_leave_nor_arrive(harness):
    root = harness.state_root("running-gap")
    entries = running_children(root, (1, 2))
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    sample_cards(page)
    record_fades(page)
    page.goto(url + "/")
    cards = page.locator('section[data-part="running"] > ul > li')
    expect(cards).to_have_count(2)

    (root.path / "status.json").unlink()
    expect(page.locator('section[data-part="running"]')).to_have_count(0, timeout=10_000)
    # While the section is gone, demo-2 finishes and demo-3 starts.
    root.end_child("demo-2", state="ended", ended_at="2026-01-02T03:30:00Z", outcome="complete")
    root.insert_child(
        id="demo-3", number=3, project="demo", kind="issue", slot=2, state="running",
        started_at="2026-01-02T03:00:00Z",
    )
    third = {"slot": 2, "project": "demo", "child": 3, "started": "2026-01-02T03:00:00Z"}
    root.write_status(
        size=4, busy={0: ("demo", 1), 2: ("demo", 3)}, children=[entries[0], third]
    )
    expect(cards).to_have_count(2, timeout=10_000)
    page.wait_for_timeout(600)

    # The section comes back as a first draw: no stale card leaves, and none of the cards arrives.
    assert [f for f in fades(page) if f["part"] == "running"] == []
    after = [f for f in running_frames(page) if any(c["key"] == "demo-3" for c in f)]
    assert len(after) >= 5, len(after)
    assert all(
        [c["key"] for c in f] == ["demo-1", "demo-3"] and all(c["opacity"] == 1 and c["margin"] == 0 for c in f)
        for f in after
    ), after[:3]
    assert not any(c["key"] == "demo-2" for f in after for c in f)


def sample_ledger(page):
    """Records, on every frame from before the page's own scripts run, the running cards and the History
    headings and rows in `window.__ledger`, so that the two panels can be compared frame by frame."""
    page.add_init_script(
        """
        window.__ledger = [];
        const measure = (el) => {
            const box = el.getBoundingClientRect();
            return {
                key: el.dataset.key, tag: el.localName, top: box.top, height: box.height, text: el.textContent,
                opacity: parseFloat(getComputedStyle(el).opacity), inert: el.inert,
                logs: el.querySelector('section[data-part="open-child"] pre[data-log]')?.textContent ?? null,
            };
        };
        const sample = () => {
            window.__ledger.push({
                sentences: [...document.querySelectorAll('section[data-part="history"] > p')].map((p) => p.textContent),
                running: [...document.querySelectorAll('section[data-part="running"] > ul > li')].map(measure),
                history: [...document.querySelectorAll('section[data-part="history"] > h3, section[data-part="history"] > ul > li')].map(measure),
            });
            requestAnimationFrame(sample);
        };
        requestAnimationFrame(sample);
        """
    )


def ledger_frames(page):
    return page.evaluate("window.__ledger")


def in_one_live_round(page, write):
    """Runs `write` while the page's next Live ask is held. A Child's end is two writes, the Events database's and
    status.json's, and a refresh that read between them would end its History row and its Running card a second apart."""
    held = []
    page.route("**/api/v0/live", lambda route: held.append(route))
    wait_for_held(page, held, 1)
    write()
    for route in held:
        route.continue_()
    page.unroute("**/api/v0/live")


def test_a_child_that_finishes_in_a_live_refresh_fades_in_and_opens_its_history_row_as_its_running_card_leaves(harness):
    root = harness.state_root("history-arrives")
    seeded_history(root, 3)
    running_children(root, (1, 2))
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False)
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/")
    rows = page.locator('section[data-part="history"] > ul > li')
    expect(rows).to_have_count(3)
    expect(page.locator('section[data-part="running"] > ul > li')).to_have_count(2)

    # demo-2 ends after every seeded Child, on the same day, so its row is the new first one.
    def finish():
        root.end_child("demo-2", state="ended", ended_at="2026-01-01T10:30:00Z", outcome="complete")
        root.write_status(size=4, busy={0: ("demo", 1)}, children=[{"slot": 0, "project": "demo", "child": 1, "started": "2026-01-02T01:00:00Z"}])

    in_one_live_round(page, finish)
    expect(rows).to_have_count(4, timeout=10_000)
    page.wait_for_timeout(600)

    frames = ledger_frames(page)
    mine = ledger_run(frames, "demo-2")
    assert_arrives(mine)
    heights = [c["height"] for _, c in mine]

    # The row below is carried down by the arriving row's whole height, frame by frame and without a step.
    below, heading = child_id(3), next(c["key"] for c in mine[-1][0]["history"] if c["tag"] == "h3")
    base = None
    steps = []
    for frame, row in mine:
        moved = ledger_item(frame["history"], below)["top"] - ledger_item(frame["history"], heading)["top"]
        base = moved if base is None else base
        steps.append(moved - base)
        assert abs((moved - base) - (row["height"] - heights[0])) <= 1, (moved - base, row["height"])
    total = steps[-1]
    assert total > 20, total
    assert max(b - a for a, b in zip(steps, steps[1:])) < 0.5 * total, steps

    # Over the same frames the Child's Running card fades out and closes.
    cards = [(f, ledger_item(f["running"], "demo-2")) for f in frames if ledger_item(f["running"], "demo-2") is not None]
    assert any(c["opacity"] < 1 for _, c in cards), [c["opacity"] for _, c in cards]
    assert any(
        (c := ledger_item(f["running"], "demo-2")) is not None and c["opacity"] < 1 and ledger_item(f["history"], "demo-2") is not None
        and ledger_item(f["history"], "demo-2")["opacity"] < 1
        for f in frames
    )
    # The page does not jump: no frame moves the History heading by more than half the card that leaves.
    whole = cards[0][1]["height"]
    tops = [ledger_item(f["history"], heading)["top"] for f in frames if ledger_item(f["history"], heading) is not None]
    assert max(abs(b - a) for a, b in zip(tops, tops[1:])) < 0.5 * whole, tops

    seen = sorted((f["key"], f["name"]) for f in fades(page) if f["part"] == "history")
    assert seen == [("demo-2", "fade-in"), ("demo-2", "row-open")], seen


def ledger_item(items, key):
    return next((c for c in items if c["key"] == key), None)


def ledger_run(frames, key):
    """The frames, each with the History item `key` as drawn in it, that hold that item."""
    return [(f, c) for f in frames if (c := ledger_item(f["history"], key)) is not None]


def assert_arrives(mine):
    """A History item's run of frames from its arrival: it fades in and opens, neither going back."""
    assert len(mine) >= 5, f"{len(mine)} frames with the arriving item"
    opacities = [c["opacity"] for _, c in mine]
    heights = [c["height"] for _, c in mine]
    assert opacities[0] < 0.5 and opacities[-1] == 1, opacities
    assert opacities == sorted(opacities) and any(0 < o < 1 for o in opacities), opacities
    assert heights[0] < 0.4 * heights[-1] and heights == sorted(heights), heights


def assert_leaves(mine):
    """A History item's run of frames until it is removed: it fades where it is at the height it had, its text
    unchanged, and only then does its height close."""
    assert len(mine) >= 10, f"{len(mine)} frames with the leaving item"
    opacities = [c["opacity"] for _, c in mine]
    heights = [c["height"] for _, c in mine]
    assert opacities[0] == 1 and opacities[-1] == 0, opacities
    assert opacities == sorted(opacities, reverse=True) and any(0 < o < 1 for o in opacities), opacities
    assert heights == sorted(heights, reverse=True) and heights[-1] < 0.1 * heights[0], heights
    assert all(h == heights[0] for h, o in zip(heights, opacities) if o > 0.05), heights
    assert any(0 < h < heights[0] for h in heights), heights
    assert len({c["text"] for _, c in mine}) == 1, {c["text"] for _, c in mine}


def carried_by(mine, below):
    """Per frame of `mine`, how far `below`, an item under `mine`'s own, is from where the first frame had it."""
    start = ledger_item(mine[0][0]["history"], below)["top"]
    return [ledger_item(frame["history"], below)["top"] - start for frame, _ in mine]


def assert_moves_smoothly(steps, away):
    """`steps` go the way `away` says (+1 down, -1 up) in the end, never back, and no frame takes half of all of it."""
    total = abs(steps[-1])
    assert total > 20, steps
    assert all(away * (b - a) >= -0.5 for a, b in zip(steps, steps[1:])), steps
    assert max(abs(b - a) for a, b in zip(steps, steps[1:])) < 0.5 * total, steps


def assert_removal_is_not_a_step(frames, mine, below):
    """The first frame without the item holds `below` where the last frame with it did, give or take the last step."""
    key = mine[-1][1]["key"]
    gone = next(f for f in frames[frames.index(mine[-1][0]) + 1 :] if ledger_item(f["history"], key) is None)
    last = abs(ledger_item(mine[-1][0]["history"], below)["top"] - ledger_item(mine[-2][0]["history"], below)["top"])
    step = abs(ledger_item(gone["history"], below)["top"] - ledger_item(mine[-1][0]["history"], below)["top"])
    assert step <= max(1, last) + 0.5, (step, last)


def ended_child(root, number, day, **columns):
    """An ended Child numbered `number` that began at 01:00 UTC on `day` (a date) and ended half an hour on."""
    root.insert_child(
        id=child_id(number), number=number, project="demo", kind="issue", slot=0, state="ended",
        started_at=f"{day}T01:00:00Z", ended_at=f"{day}T01:30:00Z", outcome="complete", **columns,
    )


def headings_in(frame):
    return [c["key"] for c in frame["history"] if c["tag"] == "h3"]


def test_a_row_arriving_as_the_first_of_a_new_day_brings_its_heading_in_and_the_earlier_days_slide_down_together(harness):
    root = harness.state_root("history-new-day")
    seeded_history(root, 3)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False, timezone_id="UTC")
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/")
    rows = page.locator('section[data-part="history"] > ul > li')
    expect(rows).to_have_count(3)

    ended_child(root, 4, "2026-01-03")
    expect(rows).to_have_count(4, timeout=10_000)
    page.wait_for_timeout(600)

    frames = ledger_frames(page)
    new_day, earlier = headings_in(frames[-1])
    new_row, earlier_row = child_id(4), child_id(3)
    assert_arrives(ledger_run(frames, new_row))
    assert_arrives(ledger_run(frames, new_day))

    # The heading and the row come in over the same frames, and the earlier day's heading and rows go down together.
    mine = ledger_run(frames, new_row)
    both = [ledger_item(f["history"], new_day) for f, _ in mine]
    assert both[0]["opacity"] < 0.5 and both[0]["height"] < 0.4 * both[-1]["height"], both
    heading_down = carried_by(mine, earlier)
    assert_moves_smoothly(heading_down, 1)
    assert [round(b - a, 1) for a, b in zip(heading_down, carried_by(mine, earlier_row))] == [0] * len(mine), (
        heading_down, carried_by(mine, earlier_row),
    )
    # It goes down by the whole of the heading's and the row's new space.
    assert heading_down[-1] > both[-1]["height"] + mine[-1][1]["height"], (heading_down[-1], both[-1], mine[-1][1])

    seen = sorted((f["key"], f["name"]) for f in fades(page) if f["part"] == "history")
    assert seen == sorted([(new_day, "fade-in"), (new_day, "heading-open"), (new_row, "fade-in"), (new_row, "row-open")]), seen


def delete_child(root, id):
    root.events.execute("DELETE FROM children WHERE id = ?", (id,))


def test_a_row_a_refresh_drops_fades_out_and_then_closes_with_no_step_when_it_is_removed(harness):
    root = harness.state_root("history-row-leaves")
    seeded_history(root, 3)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False, timezone_id="UTC")
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/")
    rows = page.locator('section[data-part="history"] > ul > li')
    expect(rows).to_have_count(3)

    # The middle row goes: the Child's record is removed from the Events database.
    delete_child(root, child_id(2))
    expect(rows).to_have_count(2, timeout=10_000)
    page.wait_for_timeout(600)

    frames = ledger_frames(page)
    leaving, above, below = child_id(2), child_id(3), child_id(1)
    mine = ledger_run(frames, leaving)
    assert_leaves(mine)
    # The row's whole space carries the row below up, the one above stays, and the frame that removes it moves nothing.
    steps = carried_by(mine, below)
    assert_moves_smoothly(steps, -1)
    assert -steps[-1] > 0.9 * mine[0][1]["height"], (steps[-1], mine[0][1])
    assert carried_by(mine, above) == [0] * len(mine)
    assert_removal_is_not_a_step(frames, mine, below)
    assert headings_in(frames[-1]) == headings_in(mine[0][0]) and len(headings_in(frames[-1])) == 1

    seen = sorted((f["key"], f["name"]) for f in fades(page) if f["part"] == "history")
    assert seen == [(leaving, "fade-out"), (leaving, "row-close")], seen


def test_a_day_a_refresh_leaves_empty_loses_its_heading_as_its_last_row_leaves(harness):
    root = harness.state_root("history-day-leaves")
    seeded_history(root, 3)
    ended_child(root, 4, "2026-01-03")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False, timezone_id="UTC")
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/")
    rows = page.locator('section[data-part="history"] > ul > li')
    expect(rows).to_have_count(4)

    delete_child(root, child_id(4))
    expect(rows).to_have_count(3, timeout=10_000)
    page.wait_for_timeout(600)

    frames = ledger_frames(page)
    earlier = headings_in(frames[-1])[0]
    day = next(k for k in headings_in(ledger_run(frames, child_id(4))[0][0]) if k != earlier)
    leaving = child_id(4)
    assert_leaves(ledger_run(frames, leaving))
    assert_leaves(ledger_run(frames, day))
    # The earlier day, its heading and rows together, is carried up by the heading's space and the row's, smoothly.
    mine = ledger_run(frames, leaving)
    steps = carried_by(mine, earlier)
    assert_moves_smoothly(steps, -1)
    assert [round(a - b, 1) for a, b in zip(steps, carried_by(mine, child_id(3)))] == [0] * len(mine)
    first = ledger_run(frames, day)[0][1]
    assert -steps[-1] > first["height"] + mine[0][1]["height"], (steps[-1], first, mine[0][1])
    assert_removal_is_not_a_step(frames, mine, earlier)

    seen = sorted((f["key"], f["name"]) for f in fades(page) if f["part"] == "history")
    assert seen == sorted([(day, "fade-out"), (day, "heading-close"), (leaving, "fade-out"), (leaving, "row-close")]), seen


def test_a_leaving_history_row_and_day_heading_take_no_clicks_and_are_hidden_from_assistive_technology(harness):
    root = linked_history(harness, "history-leave-inert", 3)
    ended_child(root, 4, "2026-01-03", child_log=str(root.write_log("finished-4.log", "line of 4\n")))
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False, timezone_id="UTC")
    page.goto(url + "/")
    history = page.locator('section[data-part="history"]')
    rows = history.locator("> ul > li")
    expect(rows).to_have_count(4)
    expect(history.get_by_role("heading", level=3)).to_have_count(2)
    # A leave takes 350 ms; slowed, there is time to try the row.
    page.evaluate(
        """() => {
            const sheet = new CSSStyleSheet();
            sheet.replaceSync('section[data-part="history"] [data-fade="out"] { animation-duration: 4s !important; }');
            document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
        }"""
    )
    before = page.url
    delete_child(root, child_id(4))
    leaving = history.locator('li[data-fade="out"]')
    expect(leaving).to_have_count(1, timeout=10_000)
    day = history.locator('h3[data-fade="out"]')
    expect(day).to_have_count(1)

    for item in (leaving, day):
        expect(item).to_have_attribute("inert", "")
        expect(item).to_have_attribute("aria-hidden", "true")
    assert leaving.get_by_role("link").count() == 0
    assert history.get_by_role("heading", level=3).count() == 1
    assert history.get_by_role("link", name=re.compile("4")).count() == 0
    for target in (leaving.locator("a[data-open]"), leaving):
        box = target.bounding_box()
        page.mouse.click(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
    page.wait_for_timeout(300)
    assert page.url == before, page.url
    assert page.locator('section[data-part="open-child"]').count() == 0

    expect(rows).to_have_count(3, timeout=15_000)
    expect(history.locator("h3")).to_have_count(1)


def test_the_first_row_at_all_replaces_the_none_yet_sentence_as_its_row_and_day_arrive(harness):
    root = harness.state_root("history-first-row")
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False, timezone_id="UTC")
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/")
    sentence = page.locator('section[data-part="history"] > p', has_text="No Child has finished yet.")
    expect(sentence).to_have_count(1)

    ended_child(root, 1, "2026-01-03")
    rows = page.locator('section[data-part="history"] > ul > li')
    expect(rows).to_have_count(1, timeout=10_000)
    page.wait_for_timeout(600)

    frames = ledger_frames(page)
    said = [bool(any("No Child has finished yet." in s for s in f["sentences"])) for f in frames]
    shown = [bool(f["history"]) for f in frames]
    assert any(said) and any(shown)
    # The sentence goes in the draw the row and its day come in, so that no frame holds both or neither between.
    last = max(i for i, s in enumerate(said) if s)
    assert not any(said[i] and shown[i] for i in range(len(frames))), "both at once"
    assert shown[last + 1] and all(shown[last + 1 :]), (last, shown[last - 1 :])
    assert_arrives(ledger_run(frames, child_id(1)))
    day = headings_in(frames[-1])[0]
    assert_arrives(ledger_run(frames, day))

    seen = sorted((f["key"], f["name"]) for f in fades(page) if f["part"] == "history")
    assert seen == sorted([(day, "fade-in"), (day, "heading-open"), (child_id(1), "fade-in"), (child_id(1), "row-open")]), seen


def test_a_child_that_finishes_with_its_logs_open_arrives_in_history_at_once_with_its_logs_open(harness):
    root = harness.state_root("history-open-arrives")
    seeded_history(root, 2)
    log = root.write_log("demo-1.log", "first line\n")
    root.insert_child(
        id="demo-1", number=9, project="demo", kind="issue", slot=0, state="running",
        started_at="2026-01-02T01:00:00Z", child_log=str(log),
    )
    running = {"slot": 0, "project": "demo", "child": 9, "started": "2026-01-02T01:00:00Z"}
    root.write_status(size=2, busy={0: ("demo", 9)}, children=[running])
    url = harness.serve_with_actions(root)
    page = harness.page(width=800, reduced_motion=False, timezone_id="UTC")
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/?open=demo-1")
    expect(page.locator('section[data-part="running"] pre[data-log]')).to_contain_text("first line")
    rows = page.locator('section[data-part="history"] > ul > li')
    expect(rows).to_have_count(2)

    def finish():
        root.end_child("demo-1", state="ended", ended_at="2026-01-02T03:30:00Z", outcome="complete")
        root.write_status(size=2)

    in_one_live_round(page, finish)
    expect(rows).to_have_count(3, timeout=10_000)
    page.wait_for_timeout(600)

    frames = ledger_frames(page)
    mine = ledger_run(frames, "demo-1")
    assert len(mine) >= 5
    # From its first frame it is whole, with its logs panel drawn, and neither opening nor fading. The log's own text
    # lands a frame on, as it does wherever a panel is opened, and is the only thing that adds to the row's height.
    assert {c["opacity"] for _, c in mine} == {1}, [c["opacity"] for _, c in mine]
    assert mine[0][1]["logs"] is not None and "first line" in mine[-1][1]["logs"], (mine[0][1]["logs"], mine[-1][1]["logs"])
    heights = [c["height"] for _, c in mine]
    assert heights == sorted(heights) and len(set(heights)) <= 2, heights
    # The day's heading, new with the row, comes at once too.
    day = headings_in(mine[0][0])[0]
    assert {(c["opacity"], c["height"]) for _, c in ledger_run(frames, day)} == {(1, ledger_run(frames, day)[0][1]["height"])}

    assert [f for f in fades(page) if f["part"] == "history"] == []
    expect(rows.first.locator('section[data-part="open-child"] pre[data-log]')).to_contain_text("first line")


def history_sets(frames):
    """The keys of the History items each distinct draw held, in order. Frames before the first item are left out, and
    a run of frames holding the same items counts once."""
    drawn = []
    for frame in frames:
        keys = tuple(c["key"] for c in frame["history"])
        if drawn or keys:
            if not drawn or drawn[-1] != keys:
                drawn.append(keys)
    return drawn


def assert_history_still(frames, page):
    """No History item is ever part way faded or open, none has an animation started, and each kind keeps one height."""
    assert [f for f in fades(page) if f["part"] == "history"] == []
    assert page.locator('section[data-part="history"] [data-fade]').count() == 0
    items = [c for f in frames for c in f["history"]]
    assert items and all(c["opacity"] == 1 for c in items), {c["opacity"] for c in items}
    for tag in ("li", "h3"):
        heights = {c["height"] for c in items if c["tag"] == tag}
        assert len(heights) == 1, (tag, heights)


def test_a_refresh_that_only_updates_a_history_row_changes_it_in_place_without_a_fade_or_slide(harness):
    root = harness.state_root("history-updates")
    seeded_history(root, 3)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False, timezone_id="UTC")
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/")
    rows = page.locator('section[data-part="history"] > ul > li')
    expect(rows).to_have_count(3)
    page.wait_for_timeout(2500)  # two of the page's own one-second draws

    # The middle row's outcome and its pull request change, in a refresh that brings the same three rows.
    root.end_child(child_id(2), outcome="failed", pr_url="https://example.com/demo/pull/2")
    changed = page.locator(f'section[data-part="history"] li[data-key="{child_id(2)}"]', has_text="failed")
    expect(changed).to_have_count(1, timeout=10_000)
    page.wait_for_timeout(600)

    frames = ledger_frames(page)
    assert_history_still(frames, page)
    assert len(history_sets(frames)) == 1, history_sets(frames)
    # No row moves: each keeps its top relative to the heading, frame by frame.
    heading = headings_in(frames[-1])[0]
    for key in (child_id(1), child_id(2), child_id(3)):
        offsets = {
            round(ledger_item(f["history"], key)["top"] - ledger_item(f["history"], heading)["top"], 1)
            for f in frames
            if f["history"]
        }
        assert len(offsets) == 1, (key, offsets)
    assert ledger_item(frames[-1]["history"], child_id(2))["text"] != ledger_item(
        next(f for f in frames if f["history"])["history"], child_id(2)
    )["text"], "the row did not change"


def test_history_drawn_on_load_and_on_coming_back_from_events_does_not_fade_or_slide(harness):
    root = harness.state_root("history-still")
    seeded_history(root, 3)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False, timezone_id="UTC")
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/")
    rows = page.locator('section[data-part="history"] > ul > li')
    expect(rows).to_have_count(3)

    page.locator("header nav").get_by_role("link", name="Events", exact=True).click()
    page.wait_for_url(url + "/events")
    expect(rows).to_have_count(0)
    page.go_back()
    expect(rows).to_have_count(3)
    page.wait_for_timeout(600)

    frames = ledger_frames(page)
    assert_history_still(frames, page)
    # However the page came back, its first draw of History held the heading and all three rows, as did every later one.
    assert {len(keys) for keys in history_sets(frames) if keys} == {4}, history_sets(frames)
    assert frames[-1]["history"] and frames[-1]["history"][0]["tag"] == "h3"


def test_changing_a_history_filter_swaps_the_rows_in_one_draw_without_a_fade_or_slide(harness):
    root = harness.state_root("history-filter-swap")
    seeded_history(root, 3)
    for number in (4, 5):
        root.insert_child(
            id=child_id(number), number=number, project="other", kind="issue", slot=1, state="ended",
            started_at=f"2026-01-01T0{number}:00:00Z", ended_at=f"2026-01-01T0{number}:30:00Z", outcome="complete",
        )
    root.write_status(size=2, projects=[{"name": "demo"}, {"name": "other"}])
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False, timezone_id="UTC")
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/")
    history = page.locator('section[data-part="history"]')
    rows = history.locator("> ul > li")
    expect(rows).to_have_count(5)
    page.evaluate("window.__marker = 'same document'")

    history.locator('a[href*="project=other"]').first.click()
    expect(rows).to_have_count(2)
    history.locator('a[href*="project=demo"]').first.click()
    expect(rows).to_have_count(3)
    page.wait_for_timeout(600)
    assert page.evaluate("window.__marker") == "same document", "the filter loaded the page again"

    frames = ledger_frames(page)
    assert_history_still(frames, page)
    # Every draw is one whole set of rows, old and new never together: all, the other Project's, then the first's own.
    numbers = lambda keys: sorted(int(k[-12:], 16) for k in keys if k.startswith("0190"))
    assert [numbers(keys) for keys in history_sets(frames)] == [[1, 2, 3, 4, 5], [4, 5], [1, 2, 3]], history_sets(frames)


def test_loading_older_history_adds_its_rows_in_one_draw_without_a_fade_or_slide(harness):
    root = harness.state_root("history-older-still")
    seeded_history(root, 8)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False, timezone_id="UTC")
    page.set_viewport_size({"width": 800, "height": 200})
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/?size=3")
    history = page.locator('section[data-part="history"]')
    expect(history.locator("> ul > li")).to_have_count(3)

    page.evaluate("scrollTo(0, document.documentElement.scrollHeight)")
    expect(history.locator("> ul > li")).to_have_count(8)
    page.wait_for_timeout(600)

    frames = ledger_frames(page)
    assert_history_still(frames, page)
    numbers = lambda keys: [int(k[-12:], 16) for k in keys if k.startswith("0190")]
    drawn = [numbers(keys) for keys in history_sets(frames)]
    # Each draw holds the rows of the one before, in the same order, and more: nothing leaves, nothing is redrawn.
    assert drawn[0] == [8, 7, 6] and drawn[-1] == [8, 7, 6, 5, 4, 3, 2, 1], drawn
    assert all(later[: len(earlier)] == earlier and len(later) > len(earlier) for earlier, later in zip(drawn, drawn[1:])), drawn
    # The rows already there are not moved by the ones that arrive below them.
    heading = headings_in(frames[-1])[0]
    offsets = {
        round(ledger_item(f["history"], child_id(6))["top"] - ledger_item(f["history"], heading)["top"], 1)
        for f in frames
        if ledger_item(f["history"], child_id(6))
    }
    assert len(offsets) == 1, offsets


def test_with_reduced_motion_history_rows_come_and_go_in_one_draw(harness):
    root = harness.state_root("history-reduced")
    seeded_history(root, 3)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=True, timezone_id="UTC")
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/")
    rows = page.locator('section[data-part="history"] > ul > li')
    expect(rows).to_have_count(3)

    # A row that is the first of a new day arrives, and then one of the earlier day's goes.
    ended_child(root, 4, "2026-01-03")
    expect(rows).to_have_count(4, timeout=10_000)
    delete_child(root, child_id(2))
    expect(rows).to_have_count(3, timeout=10_000)
    page.wait_for_timeout(600)

    frames = ledger_frames(page)
    assert_history_still(frames, page)
    new_day, earlier = headings_in(frames[-1])
    assert history_sets(frames) == [
        (earlier, child_id(3), child_id(2), child_id(1)),
        (new_day, child_id(4), earlier, child_id(3), child_id(2), child_id(1)),
        (new_day, child_id(4), earlier, child_id(3), child_id(1)),
    ], history_sets(frames)


def test_the_last_history_row_leaves_before_the_none_yet_sentence_takes_its_place(harness):
    root = harness.state_root("history-last-row")
    seeded_history(root, 1)
    url = harness.serve(root)
    page = harness.page(width=800, reduced_motion=False, timezone_id="UTC")
    sample_ledger(page)
    record_fades(page)
    page.goto(url + "/")
    rows = page.locator('section[data-part="history"] > ul > li')
    expect(rows).to_have_count(1)

    delete_child(root, child_id(1))
    sentence = page.locator('section[data-part="history"] > p', has_text="No Child has finished yet.")
    expect(sentence).to_have_count(1, timeout=10_000)
    page.wait_for_timeout(300)

    frames = ledger_frames(page)
    said = [any("No Child has finished yet." in s for s in f["sentences"]) for f in frames]
    shown = [bool(f["history"]) for f in frames]
    assert any(said) and any(shown)
    # The sentence is never drawn beside the row or its day, and is the first thing drawn once they are gone.
    assert not any(a and b for a, b in zip(said, shown)), "the sentence stood beside the row"
    last = max(i for i, b in enumerate(shown) if b)
    assert said[last + 1], "a frame passed with neither the row nor the sentence"
    assert_leaves(ledger_run(frames, child_id(1)))

    day = headings_in(frames[last])[0]
    seen = sorted((f["key"], f["name"]) for f in fades(page) if f["part"] == "history")
    assert seen == sorted([(day, "fade-out"), (day, "heading-close"), (child_id(1), "fade-out"), (child_id(1), "row-close")]), seen


TESTS = [
    test_the_ledger_loads_at_320_pixels_with_reduced_motion,
    test_a_slot_taken_between_refreshes_shows_without_a_reload,
    test_the_apps_ledger_has_one_top_level_heading_and_named_sections_at_320_pixels,
    test_the_apps_ledger_loads_older_history_as_the_end_nears_the_view,
    test_tabbing_to_the_last_row_loads_older_rows_and_focus_stays_on_that_row,
    test_loaded_rows_survive_a_live_update_and_a_new_child_joins_at_the_top,
    test_an_open_child_among_the_history_rows_stays_open_as_more_load,
    test_a_history_load_that_fails_is_tried_again_after_a_poll_period_not_at_once,
    test_the_end_of_history_says_no_older_child_and_asks_no_more,
    test_an_older_history_load_is_announced_politely_outside_the_app,
    test_the_announcing_region_survives_a_live_update_and_a_move_between_pages,
    test_a_history_that_reaches_its_cap_says_so_and_asks_no_more,
    test_a_running_cards_link_covers_its_line_and_not_its_peek_in_the_apps_ledger,
    test_an_open_running_card_hides_its_peek_while_its_logs_are_shown_and_the_peek_returns_after_they_fold_up,
    test_with_actions_off_the_apps_ledger_offers_no_project_controls_and_carries_no_token,
    test_abort_opens_its_dialog_modally_and_sends_nothing_until_confirmed,
    test_escape_and_cancel_shut_the_abort_dialog_and_return_focus_to_abort,
    test_a_timed_refresh_that_changes_the_card_leaves_its_abort_dialog_open_with_focus_inside,
    test_a_child_finishing_while_its_abort_dialog_is_open_takes_the_dialog_with_its_card,
    test_the_abort_glyph_names_no_html_command_and_the_script_opens_the_dialog,
    test_abort_stays_at_the_end_of_a_wrapped_run_line_clear_of_the_timer_at_320_pixels,
    test_abort_is_reached_opened_and_confirmed_by_keyboard_and_sends_one_request,
    test_an_abort_confirmed_while_katabatic_is_not_running_says_so_in_the_cards_mark,
    test_a_pending_abort_leaves_its_glyph_in_place_but_unavailable_and_asks_once,
    test_a_confirmed_abort_shows_pending_at_once_and_aborting_only_once_katabatic_took_it_up,
    test_a_refused_abort_shows_katabatics_reason_in_the_cards_mark_and_the_card_is_not_aborting,
    test_an_abort_katabatic_does_not_take_up_within_the_requests_max_age_goes_stale,
    test_an_abort_from_a_stale_page_shows_its_reason_in_the_cards_mark,
    test_the_cards_abort_marks_are_announced_as_a_status_in_the_accessibility_snapshot,
    test_with_actions_off_every_move_to_and_from_the_ledger_is_in_app,
    test_focus_stays_on_a_focused_link_through_a_timed_refresh,
    test_the_open_childs_log_follows_appended_lines,
    test_clicking_a_running_card_opens_its_logs_beneath_it_without_a_page_load_and_the_address_shows_open,
    test_the_open_log_on_the_ledger_grows_as_its_file_does,
    test_opening_from_a_running_card_leaves_the_scroll_where_it_was,
    test_clicking_a_slot_card_scrolls_its_running_card_into_view_and_focuses_the_logs,
    test_a_slot_cards_pending_scroll_is_abandoned_when_the_reader_scrolls_before_the_logs_are_drawn,
    test_with_reduced_motion_a_slot_cards_scroll_is_instant,
    test_loading_the_ledger_with_a_child_open_does_not_scroll,
    test_the_open_cards_run_line_closes_it_and_clicking_again_reopens_it,
    test_loading_the_ledger_with_open_opens_that_child_and_an_unknown_id_opens_nothing,
    test_clicking_a_history_row_opens_its_logs_inside_it_without_a_page_load_and_clicking_again_closes_them,
    test_a_finished_childs_log_that_was_pruned_says_pruned_in_its_row,
    test_changing_a_history_filter_with_a_child_open_keeps_it_open,
    test_opening_a_child_on_the_ledger_draws_its_logs_down_to_their_full_size,
    test_closing_a_child_on_the_ledger_draws_its_logs_up_before_they_are_removed,
    test_the_run_line_toggle_draws_the_open_logs_up_before_they_are_removed,
    test_closing_a_running_card_with_no_peek_draws_its_logs_up_to_nothing,
    test_opening_a_history_row_draws_its_logs_down_from_nothing_without_growing_out_of_a_peek,
    test_opening_a_running_card_with_no_peek_draws_its_logs_down_from_nothing_without_growing_out_of_a_peek,
    test_opening_on_the_readable_tab_starts_its_entries_in_the_peeks_muted_colour_and_draws_them_to_their_own,
    test_opening_a_running_card_never_dips_its_height_under_the_closed_card,
    test_opening_a_running_card_whose_logs_show_only_a_loading_line_never_dips_under_the_closed_card,
    test_an_opening_running_card_ends_at_its_resting_height_with_its_tabs_in_view_and_opaque,
    test_opening_a_running_card_whose_short_log_has_long_wrapping_lines_grows_with_no_step_at_the_end,
    test_opening_a_running_card_whose_short_log_needs_no_scrollbar_keeps_its_wrapping_to_the_end_with_the_scrollbar_shown,
    test_opening_with_the_scrollbar_shown_keeps_the_log_views_right_edge_and_the_close_link_where_they_rest,
    test_closing_partway_through_an_open_starts_from_the_cards_height_and_never_draws_the_logs_past_its_bottom,
    test_closing_partway_through_an_open_on_the_readable_tab_draws_its_entries_to_the_peeks_muted_colour,
    test_closing_an_open_running_card_with_its_close_link_never_dips_its_height_under_the_closed_card,
    test_closing_an_open_running_card_with_its_run_line_toggle_never_dips_its_height_under_the_closed_card,
    test_closing_with_a_tab_whose_last_lines_differ_from_the_peek_crossfades_the_two_and_the_card_never_dips,
    test_closing_with_the_scrollbar_shown_keeps_the_log_views_right_edge_and_the_close_link_where_they_were,
    test_at_the_handover_the_log_views_last_lines_sit_where_the_peeks_do_and_the_swap_is_the_same_instant,
    test_closing_a_card_with_a_request_mark_folds_the_logs_into_the_peeks_place_and_the_mark_never_jumps,
    test_a_second_close_inside_the_fold_leaves_the_card_closed_with_its_peek_shown,
    test_a_second_close_inside_a_fold_from_another_tab_never_fades_the_shown_peek,
    test_a_move_whose_answer_comes_after_the_fold_ends_finds_the_card_open_again_and_draws_from_there,
    test_with_reduced_motion_a_running_card_swaps_its_logs_for_its_peek_in_one_draw,
    test_leaving_the_ledger_with_a_child_open_runs_no_transition,
    test_a_refresh_with_the_ledgers_child_still_open_runs_no_transition,
    test_loading_the_ledger_with_a_child_open_runs_no_transition,
    test_with_reduced_motion_emulated_opening_and_closing_a_child_on_the_ledger_runs_no_transition,
    test_loading_the_ledger_with_open_draws_the_logs_in_the_first_frame_without_asking_for_the_child,
    test_history_and_events_do_not_scroll_sideways_at_320_pixels,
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
    test_the_nav_links_carry_neither_look_nor_theme,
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
    test_an_event_recorded_while_the_events_page_is_open_shows_without_a_reload,
    test_an_open_event_row_and_a_focused_link_survive_a_live_update,
    test_following_a_filter_moves_the_events_page_without_a_reload,
    test_scrolling_to_the_end_of_the_events_feed_loads_older_events_in_place,
    test_loaded_events_survive_a_live_update_a_reload_and_back_then_forward,
    test_a_filter_link_on_a_deeper_events_feed_starts_from_the_newest,
    test_the_end_of_the_events_feed_says_no_older_events_and_asks_no_more,
    test_an_events_feed_that_reaches_its_cap_says_so_and_asks_no_more,
    test_an_older_events_load_is_announced_politely_outside_the_app,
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
    test_a_slot_taken_and_freed_updates_only_that_slots_card,
    test_a_slot_card_crossfades_in_place_as_a_child_takes_its_slot,
    test_only_a_change_of_holder_fades_a_slot_card_and_the_first_draw_does_not,
    test_a_slot_change_made_while_another_page_is_on_show_does_not_fade_on_return,
    test_with_reduced_motion_a_slot_card_swaps_at_once_and_leaves_no_copy,
    test_focus_stays_on_a_look_entry_activated_by_keyboard,
    test_a_running_cards_changing_log_does_not_fade_it,
    test_a_running_card_arriving_in_a_live_refresh_fades_in_and_slides_its_space_open,
    test_a_running_card_whose_child_finishes_fades_out_then_closes_its_space_and_is_removed,
    test_the_last_running_card_fades_and_closes_before_the_nothing_running_sentence_takes_its_place,
    test_the_first_running_card_replaces_the_nothing_running_sentence_in_the_draw_it_arrives_in_and_fades_in,
    test_with_reduced_motion_running_cards_come_and_go_in_one_draw_and_so_does_the_sentence,
    test_a_leaving_running_card_takes_no_clicks_and_is_hidden_from_assistive_technology,
    test_a_running_card_whose_child_finishes_while_its_logs_are_open_goes_at_once_and_its_logs_move_to_history,
    test_a_child_that_comes_back_while_its_card_leaves_arrives_as_a_new_card,
    test_running_cards_drawn_after_the_status_was_missing_neither_leave_nor_arrive,
    test_a_child_that_finishes_in_a_live_refresh_fades_in_and_opens_its_history_row_as_its_running_card_leaves,
    test_running_cards_drawn_on_load_and_on_coming_back_from_events_do_not_fade_or_slide,
    test_a_running_card_that_only_updates_changes_in_place_without_a_fade_or_slide,
    test_a_row_arriving_as_the_first_of_a_new_day_brings_its_heading_in_and_the_earlier_days_slide_down_together,
    test_a_row_a_refresh_drops_fades_out_and_then_closes_with_no_step_when_it_is_removed,
    test_a_day_a_refresh_leaves_empty_loses_its_heading_as_its_last_row_leaves,
    test_a_leaving_history_row_and_day_heading_take_no_clicks_and_are_hidden_from_assistive_technology,
    test_the_first_row_at_all_replaces_the_none_yet_sentence_as_its_row_and_day_arrive,
    test_a_child_that_finishes_with_its_logs_open_arrives_in_history_at_once_with_its_logs_open,
    test_a_refresh_that_only_updates_a_history_row_changes_it_in_place_without_a_fade_or_slide,
    test_history_drawn_on_load_and_on_coming_back_from_events_does_not_fade_or_slide,
    test_changing_a_history_filter_swaps_the_rows_in_one_draw_without_a_fade_or_slide,
    test_loading_older_history_adds_its_rows_in_one_draw_without_a_fade_or_slide,
    test_with_reduced_motion_history_rows_come_and_go_in_one_draw,
    test_the_last_history_row_leaves_before_the_none_yet_sentence_takes_its_place,
    test_a_second_click_on_a_cards_toggle_while_its_open_is_fetching_drops_the_open,
    test_a_second_click_on_a_cards_toggle_inside_the_close_takes_the_close_back,
    test_taking_a_close_back_while_it_is_moving_runs_it_backwards_with_no_jump_and_leaves_the_card_as_it_was,
    test_taking_a_close_back_in_its_crossfade_opens_the_logs_again_from_the_peek_with_no_jump,
    test_closing_again_after_taking_a_close_back_restarts_it_from_where_the_reversal_has_got_to,
    test_the_same_close_asked_for_again_waits_on_the_one_under_way_and_does_not_restart_it,
    test_taking_back_a_close_that_took_over_a_growing_open_ends_growing_on_with_no_jump,
    test_a_burst_of_clicks_on_a_running_cards_run_line_leaves_it_open_or_closed_by_parity_and_one_more_turns_it,
    test_a_burst_of_clicks_on_a_running_cards_run_line_at_a_fifth_of_the_speed_leaves_it_open_or_closed_by_parity,
    test_a_double_click_on_the_close_link_leaves_the_child_closed,
    test_a_double_click_on_a_history_rows_close_toggle_leaves_the_child_closed,
    test_a_double_click_on_a_tab_link_inside_the_open_panel_ends_on_the_new_tab,
    test_a_toggle_click_after_a_fragment_move_cancelled_its_open_opens_the_child_and_is_not_read_as_an_undo,
]


def selected_tests(names):
    by_name = {test.__name__: test for test in TESTS}
    names = list(dict.fromkeys(names))
    unknown = [name for name in names if name not in by_name]
    for name in unknown:
        print(f"unknown test: {name}", file=sys.stderr)
    if unknown:
        # Checked before Playwright starts so a typo fails at once instead of running nothing.
        sys.exit(2)
    return [by_name[name] for name in names] if names else TESTS


MAX_DEFAULT_JOBS = 8


def job_count(test_count):
    """How many worker processes, each holding a Chromium. KATABATIC_BROWSER_JOBS sets it outright;
    otherwise the build's cores (NIX_BUILD_CORES, 0 meaning all), capped so a big machine does not
    start a browser per core."""
    chosen = os.environ.get("KATABATIC_BROWSER_JOBS")
    if chosen:
        try:
            jobs = int(chosen)
        except ValueError:
            jobs = 0
        if jobs < 1:
            message = f"KATABATIC_BROWSER_JOBS must be a whole number of at least 1, not {chosen!r}"
            print(message, file=sys.stderr)
            sys.exit(2)
    else:
        cores = int(os.environ.get("NIX_BUILD_CORES") or 0) or os.cpu_count() or 1
        jobs = min(cores, MAX_DEFAULT_JOBS)
    return min(jobs, test_count)


class Chromium:
    """A worker's Playwright and its Chromium, launched on first use and again if it has crashed, so a
    crash or a failed launch fails only the test it happens in."""

    def __init__(self, playwright):
        self.playwright = playwright
        self.browser = None

    def launch(self, **options):
        # The nixpkgs browsers hold the full Chromium, not the separate headless shell Playwright picks by default.
        return self.playwright.chromium.launch(channel="chromium", **options)

    def connected(self):
        if self.browser is None or not self.browser.is_connected():
            self.close()
            self.browser = self.launch()
        return self.browser

    def close(self):
        if self.browser is not None:
            with contextlib.suppress(Exception):
                self.browser.close()
            self.browser = None


@contextlib.contextmanager
def playwright_chromium():
    # One Playwright per worker: its sync API is not thread-safe.
    with sync_playwright() as playwright:
        chromium = Chromium(playwright)
        try:
            yield chromium
        finally:
            chromium.close()


def run_tests(program, scratch, connection):
    """A worker process: runs each (number, name) the parent sends on `connection`, in a Harness of
    its own, until it is sent None. See `serve` for what it answers and captures."""
    by_name = {test.__name__: test for test in TESTS}

    def run(chromium, number, name):
        harness = Harness(chromium.connected(), program, Path(scratch) / str(number), chromium.launch)
        try:
            harness.scratch.mkdir()
            by_name[name](harness)
        finally:
            harness.close()

    serve(connection, scratch, run, playwright_chromium)


def write_whole(stream, text):
    """One write and flush, so a report never splits mid-line. Workers do not write to the check's
    output: their fds 1 and 2 point at log files, which the parent reads back into the reports."""
    stream.write(text)
    stream.flush()


def report(name, out, err, failure):
    """Writes a finished test's captured output and its `ok:` or `FAILED:` line; true if it passed."""
    if failure is None:
        if err:
            write_whole(sys.stderr, err)
        write_whole(sys.stdout, out + f"ok: {name}\n")
        return True
    if out:
        write_whole(sys.stdout, out)
    write_whole(sys.stderr, err + f"FAILED: {name}\n" + failure)
    return False


READY = "ready"


def schedule(names, jobs, scratch, target, args):
    """Runs every name in `names` exactly once across up to `jobs` worker processes, each started as
    `target(*args, scratch, connection)`, and returns how many failed. A worker sends READY once it is up
    and is given its first test only then."""
    failed = 0
    # Spawned, not forked, so no worker inherits another's browser or pipes.
    context = multiprocessing.get_context("spawn")
    pending = collections.deque(enumerate(names))
    unreported = set(names)
    # The parent hands each worker one test at a time over a pipe of its own, not through a queue
    # they share: a worker killed mid-write leaves a shared queue's lock held and stalls the rest.
    workers = {}
    assigned = {}
    ready = set()
    served = set()

    def start():
        connection, child = context.Pipe()
        process = context.Process(target=target, args=(*args, scratch, child), daemon=True)
        process.start()
        child.close()
        workers[connection] = process
        return connection

    def lose(name, reason, output=""):
        nonlocal failed
        failed += 1
        unreported.discard(name)
        write_whole(sys.stderr, f"{output}FAILED: {name}\n{reason}\n")

    def give(connection):
        """Sends the worker its next test, or None once none is left; false if it is gone."""
        task = pending.popleft() if pending else None
        try:
            connection.send(task)
        except OSError:
            if task is not None:
                pending.appendleft(task)
            return False
        if task is not None:
            assigned[connection] = task
            served.add(connection)
        return True

    def drop(connection):
        process = workers.pop(connection)
        process.join()
        task = assigned.pop(connection, None)
        was_ready, was_served = connection in ready, connection in served
        ready.discard(connection)
        served.discard(connection)
        if task is not None:
            number, name = task
            # Whatever the dying worker wrote to fd 2, its own traceback if it had one, is in the test's
            # log.
            lose(name, f"its worker process exited with code {process.exitcode} before reporting it",
                 read_log(Path(scratch) / f"{number}.log"))
        elif process.exitcode:
            # Workers empty their log into each report, so this is only what they wrote since.
            output = read_log(Path(scratch) / f"worker-{process.pid}.log")
            when = "after" if was_ready else "before"
            exited = f"a worker process exited with code {process.exitcode} {when} it was ready"
            write_whole(sys.stderr, f"{output}{exited}\n")
        # A worker that was ever given a test had got past startup, so a replacement would not just die
        # there again, and each replacement follows a test that worker consumed, so the run ends. One that
        # was never given a test is not replaced.
        if was_served and pending:
            start()

    for _ in range(jobs):
        start()
    while workers:
        for connection in multiprocessing.connection.wait(list(workers)):
            try:
                message = connection.recv()
            except (EOFError, OSError):
                drop(connection)
                continue
            if message == READY:
                ready.add(connection)
                if not give(connection):
                    drop(connection)
                continue
            name, out, err, failure = message
            del assigned[connection]
            unreported.discard(name)
            if not report(name, out, err, failure):
                failed += 1
            if not give(connection):
                drop(connection)
    for name in sorted(unreported):
        lose(name, "no worker process was left to run it")
    return failed


@contextlib.contextmanager
def fds_into(path):
    """Points fds 1 and 2 at the file `path` for the block. The fds, not just sys.stdout and sys.stderr:
    the Dashboards and browsers a test starts inherit the fds, and what they write would otherwise
    land in the check's output, split into the middle of another test's report."""
    sys.stdout.flush()
    sys.stderr.flush()
    saved = os.dup(1), os.dup(2)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.dup2(fd, 1)
        os.dup2(fd, 2)
        yield
    finally:
        sys.stdout.flush()
        sys.stderr.flush()
        os.dup2(saved[0], 1)
        os.dup2(saved[1], 2)
        for each in (fd, *saved):
            os.close(each)


def read_log(path):
    """The text in `path`; none if it was never written."""
    try:
        return Path(path).read_bytes().decode(errors="replace")
    except FileNotFoundError:
        return ""


def serve(connection, scratch, run, setup=contextlib.nullcontext):
    """The worker loop. Inside `setup()`, a context manager whose value `run` gets, it sends READY, then
    answers each (number, name) with (name, output, errors, traceback or None) until it is sent None.
    `run(context, number, name)` runs one test. Nothing it raises escapes, cleanup included; it is the
    test's traceback. Its fds 1 and 2, and so its children's, go to `scratch/<number>.log`, and what the
    worker itself wrote meanwhile to `scratch/worker-<pid>.log`; both are added to the test's errors."""
    scratch = Path(scratch)
    worker_log = scratch / f"worker-{os.getpid()}.log"
    with fds_into(worker_log):
        try:
            with setup() as context:
                serve_tasks(connection, scratch, run, context, worker_log)
        except Exception:
            # Printed while fd 2 is still the log: past this block it would reach the check's output.
            traceback.print_exc()
            sys.exit(1)


def serve_tasks(connection, scratch, run, context, worker_log):
    connection.send(READY)
    while (task := connection.recv()) is not None:
        number, name = task
        log = scratch / f"{number}.log"
        out, err = io.StringIO(), io.StringIO()
        failure = None
        with fds_into(log):
            try:
                with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                    run(context, number, name)
            except Exception:
                failure = traceback.format_exc()
        from_test = read_log(log)
        from_worker = read_log(worker_log)
        # fd 2 is O_APPEND, so what the worker writes next starts a fresh file. A write landing between
        # the read and the truncate is lost.
        os.truncate(worker_log, 0)
        connection.send((name, out.getvalue(), err.getvalue() + from_test + from_worker, failure))


def stub_worker(dying, scratch, connection):
    """A scheduler self-test worker: answers each test with one line, but dies on the `dying` names."""
    def run(context, number, name):
        if name in dying:
            os._exit(3)
        print(f"ran {name}")

    serve(connection, scratch, run)


def stub_worker_noisy(scratch, connection):
    """A self-test worker whose tests are noisy: t1 fails in its cleanup, t2 starts a child that writes
    to fd 2, t3 writes to fd 2 itself and dies, and the rest say a line."""
    def run(context, number, name):
        try:
            if name == "t2":
                subprocess.run(["sh", "-c", "printf 'child says hi\\n' >&2"], check=True)
            if name == "t3":
                os.write(2, b"last words\n")
                os._exit(3)
            print(f"ran {name}")
        finally:
            if name == "t1":
                raise RuntimeError("cleanup broke")

    serve(connection, scratch, run)


def stub_worker_exits_after_report(scratch, connection):
    """A self-test worker that is killed right after it reports t1, before it is given another test."""
    class Connection:
        def recv(self):
            return connection.recv()

        def send(self, message):
            connection.send(message)
            if isinstance(message, tuple) and message[0] == "t1":
                os._exit(3)

    serve(Connection(), scratch, lambda context, number, name: print(f"ran {name}"))


@contextlib.contextmanager
def broken_setup():
    raise RuntimeError("no browser")
    yield


def stub_worker_broken_setup(scratch, connection):
    serve(connection, scratch, lambda context, number, name: None, broken_setup)


def stub_worker_dead_on_start(scratch, connection):
    os._exit(4)


class SchedulerTests(unittest.TestCase):
    """Run by `--check-scheduler`: the scheduling, without Chromium."""

    def run_schedule(self, count, jobs, target, args):
        names = [f"t{number}" for number in range(count)]
        out, err = io.StringIO(), io.StringIO()
        with tempfile.TemporaryDirectory() as scratch:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                failed = schedule(names, jobs, scratch, target, args)
        return failed, out.getvalue(), err.getvalue()

    def test_every_test_runs_once_when_no_worker_dies(self):
        failed, out, err = self.run_schedule(10, 3, stub_worker, ((),))
        self.assertEqual(failed, 0)
        expected = [line for n in range(10) for line in (f"ok: t{n}", f"ran t{n}")]
        self.assertEqual(sorted(out.splitlines()), sorted(expected))
        self.assertEqual(err, "")

    def test_a_worker_that_dies_is_replaced_so_the_other_tests_still_run_once(self):
        dying = ("t5", "t7")  # past the first two, so some worker has reported by the time they are given out
        failed, out, err = self.run_schedule(10, 2, stub_worker, (dying,))
        self.assertEqual(failed, 2)
        self.assertEqual(sorted(line for line in out.splitlines() if line.startswith("ok:")),
                         sorted(f"ok: t{n}" for n in range(10) if f"t{n}" not in dying))
        for name in dying:
            self.assertEqual(err.count(f"FAILED: {name}\n"), 1)
        self.assertEqual(err.count("exited with code 3"), 2)
        self.assertNotIn("no worker process was left", err)

    def test_a_worker_that_dies_on_its_first_test_before_any_report_is_replaced(self):
        dying = ("t0", "t1")
        failed, out, err = self.run_schedule(10, 2, stub_worker, (dying,))
        self.assertEqual(failed, 2)
        self.assertEqual(sorted(line for line in out.splitlines() if line.startswith("ok:")),
                         sorted(f"ok: t{n}" for n in range(2, 10)))
        for name in dying:
            self.assertEqual(err.count(f"FAILED: {name}\n"), 1)
        self.assertNotIn("no worker process was left", err)

    def test_a_test_whose_cleanup_raises_fails_with_the_traceback_and_the_worker_goes_on(self):
        failed, out, err = self.run_schedule(3, 1, stub_worker_noisy, ())
        self.assertEqual(err.count("FAILED: t1\n"), 1)
        self.assertIn("RuntimeError: cleanup broke", err)
        self.assertIn("ok: t0", out)

    def test_what_a_child_writes_to_fd_2_lands_in_its_tests_report_and_nowhere_else(self):
        failed, out, err = self.run_schedule(3, 1, stub_worker_noisy, ())
        self.assertEqual(err.count("child says hi\n"), 1)
        self.assertEqual(out.count("child says hi"), 0)
        self.assertEqual([line for line in err.splitlines() if "child says hi" in line], ["child says hi"])
        self.assertIn("ok: t2", out)

    def test_a_worker_that_writes_to_fd_2_and_dies_mid_test_has_its_text_in_that_tests_report(self):
        failed, out, err = self.run_schedule(5, 1, stub_worker_noisy, ())
        self.assertEqual(failed, 2)
        self.assertEqual(err.count("last words\n"), 1)
        self.assertLess(err.index("last words\n"), err.index("FAILED: t3\n"))
        self.assertLess(err.index("FAILED: t3\n"), err.index("exited with code 3"))
        self.assertIn("ok: t4", out)

    def test_a_worker_that_dies_between_tests_is_replaced_whether_or_not_the_next_send_fails(self):
        # Whether the parent's send to the dead worker raises is a race; a parent slow to report loses it.
        def slowly(delay, reporter=report):
            def report_slowly(*arguments):
                time.sleep(delay)
                return reporter(*arguments)
            return report_slowly

        for delay in (0, 0.1) * 5:
            with unittest.mock.patch.object(sys.modules[__name__], "report", slowly(delay)):
                failed, out, err = self.run_schedule(6, 1, stub_worker_exits_after_report, ())
            self.assertNotIn("no worker process was left", err)
            self.assertNotIn("before it was ready", err)
            if delay:
                self.assertIn("exited with code 3 after it was ready\n", err)
            for number in range(6):
                name = f"t{number}"
                reported = out.count(f"ok: {name}\n") + err.count(f"FAILED: {name}\n")
                self.assertEqual(reported, 1, (name, out, err))
                if number > 2:
                    self.assertIn(f"ok: {name}\n", out)
            self.assertLessEqual(failed, 1)

    def test_a_worker_whose_setup_fails_has_its_traceback_written_whole_and_is_not_replaced(self):
        failed, out, err = self.run_schedule(4, 2, stub_worker_broken_setup, ())
        self.assertEqual(failed, 4)
        self.assertEqual(err.count("RuntimeError: no browser\n"), 2)
        self.assertEqual(err.count("a worker process exited with code 1 before it was ready\n"), 2)
        for number in range(4):
            self.assertEqual(err.count(f"FAILED: t{number}\n"), 1)

    def test_workers_that_die_at_startup_fail_every_test_once_and_are_not_replaced(self):
        failed, out, err = self.run_schedule(5, 2, stub_worker_dead_on_start, ())
        self.assertEqual(failed, 5)
        self.assertEqual(out, "")
        for number in range(5):
            self.assertEqual(err.count(f"FAILED: t{number}\n"), 1)

    def jobs(self, test_count, **environment):
        variables = {"KATABATIC_BROWSER_JOBS": "", "NIX_BUILD_CORES": "", **environment}
        with unittest.mock.patch.dict(os.environ, variables):
            return job_count(test_count)

    def test_the_job_count_is_chosen_by_the_variable_and_capped_by_the_tests(self):
        self.assertEqual(self.jobs(10, KATABATIC_BROWSER_JOBS="3"), 3)
        self.assertEqual(self.jobs(2, KATABATIC_BROWSER_JOBS="5"), 2)
        self.assertEqual(self.jobs(100, NIX_BUILD_CORES="64"), MAX_DEFAULT_JOBS)
        self.assertEqual(self.jobs(100, NIX_BUILD_CORES="2"), 2)

    def test_no_tests_start_no_workers(self):
        self.assertEqual(self.jobs(0, KATABATIC_BROWSER_JOBS="3"), 0)
        self.assertEqual(self.run_schedule(0, 0, stub_worker, ((),)), (0, "", ""))

    def test_a_job_count_that_is_not_a_positive_integer_exits_2_naming_the_variable(self):
        for value in ("many", "0", "-1", "1.5"):
            err = io.StringIO()
            with self.assertRaises(SystemExit) as raised, contextlib.redirect_stderr(err):
                self.jobs(10, KATABATIC_BROWSER_JOBS=value)
            self.assertEqual(raised.exception.code, 2)
            self.assertIn("KATABATIC_BROWSER_JOBS", err.getvalue())

    def test_closing_a_harness_whose_context_will_not_close_still_stops_its_processes(self):
        class Stuck:
            def close(self):
                raise RuntimeError("browser has crashed")

        process = subprocess.Popen(["sleep", "60"])
        self.addCleanup(process.kill)
        harness = Harness(None, "unused", tempfile.gettempdir())
        harness.contexts.append(Stuck())
        harness.processes.append(process)
        with self.assertRaisesRegex(RuntimeError, "browser has crashed"):
            harness.close()
        self.assertIsNotNone(process.poll())


def main():
    if sys.argv[1:] == ["--check-scheduler"]:
        unittest.main(argv=sys.argv[:1], module=__name__)
    tests = selected_tests(sys.argv[1:])
    program = os.environ["KATABATIC_DASHBOARD"]
    with tempfile.TemporaryDirectory() as scratch:
        names = [test.__name__ for test in tests]
        failed = schedule(names, job_count(len(tests)), scratch, run_tests, (program,))
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
