import { render } from 'preact';
import { applyToRoot, remember, remembered } from './data/appearance.ts';
import { loadChild, readChild } from './data/child.ts';
import { freezable, pageNow } from './data/clock.ts';
import { loadEvents, readEvents } from './data/feed.ts';
import { loadHistory, readHistory } from './data/history.ts';
import { readLive } from './data/live.ts';
import { createPoller } from './data/poller.ts';
import { loadProjects, readProjects } from './data/projects.ts';
import type { ChildAnswer } from './data/child.ts';
import { createPauses } from './data/pauses.ts';
import { createRequests } from './data/requests.ts';
import { readToken } from './data/token.ts';
import { childId, createRouter, movedPage, pagePath, type PagePath } from './data/router.ts';
import type { PauseAction, RequestKind } from './meaning/actions.ts';
import { appearance, rootAttributes, type Theme } from './meaning/appearance.ts';
import { noSuchPage, ownPath } from './meaning/chrome.ts';
import { openedChild } from './meaning/ledger.ts';
import { differsOnlyInOpenChild, parseQuery, rawQuery, type PageQuery } from './meaning/query.ts';
import { reloadedBefore, reloadNow, type Moment } from './meaning/reload.ts';
import { announce } from './presentation/announcer.ts';
import { Header } from './presentation/header.tsx';
import { MissingMain } from './presentation/missing.tsx';
import { childLayout, eventsLayout, Layout, ledgerLayout, projectsLayout } from './presentation/panels.tsx';
import { Progress } from './presentation/progress.tsx';
import { foldClose, foldOpen, reverseClose } from './presentation/fold.ts';
import { pageView } from './view.ts';

const root = document.getElementById('app');
let query = parseQuery(location.search);
// Only `/`, `/events`, `/projects` and a Child's are pages; at any other address the server has none and the app says so.
// The page on show changes as the app moves between them.
let shownPath: PagePath | null = pagePath(location.pathname);
// The list the page was served with; only when it carries none this build can read is it asked for, before anything
// draws, so the answer is on its way while the header is drawn.
const eventsBlock = shownPath === '/events' ? document.getElementById('events') : null;
const inlined = readEvents(eventsBlock?.textContent ?? null, eventsBlock?.dataset.etag ?? null);
const answer = shownPath === '/events' && inlined === null ? loadEvents(query) : null;
const projectsBlock = shownPath === '/projects' ? document.getElementById('projects') : null;
const inlinedProjects = readProjects(projectsBlock?.textContent ?? null, projectsBlock?.dataset.etag ?? null);
const projectsAnswer = shownPath === '/projects' && inlinedProjects === null ? loadProjects() : null;
// A Child's facts come with its page, and with the Ledger's when one is open there; only when the page carries none this
// build can read are they asked for (by the Child page at once, by the Ledger's first Live round).
const bootChild = shownPath === null ? null : childId(shownPath);
const openedOnLedger = shownPath === '/' ? openedChild(query) : null;
const childBlock = bootChild === null && openedOnLedger === null ? null : document.getElementById('child');
const inlinedChild = readChild(childBlock?.textContent ?? null, childBlock?.dataset.etag ?? null);
const childAnswer = bootChild === null || inlinedChild !== null ? null : loadChild(bootChild);
// The Ledger's History comes with the page too, as a block named `history`.
const historyBlock = shownPath === '/' ? document.getElementById('history') : null;
const inlinedHistory = readHistory(historyBlock?.textContent ?? null, historyBlock?.dataset.etag ?? null);
const historyAnswer = shownPath === '/' && inlinedHistory === null ? loadHistory(query) : null;

const defaultLook = document.documentElement.dataset.defaultLook ?? 'ledger';
// The first-frame script has already put this on the root element, from the same inputs.
let inForce = appearance(query.get('look'), remembered(), defaultLook);
// Once the page is updated its figures stop where they were, so they are not mistaken for live ones.
const clock = freezable(pageNow);
const visible = (): boolean => document.visibilityState === 'visible';

// The page's own build, under which a reload is remembered for the rest of the tab's life.
const reloadKey = 'katabatic-reloaded-from';
const ownBuild = document.documentElement.dataset.build ?? null;

// A deeper History or Events feed is written into the address in place, never pushed, so Back still leaves the page. `shownSearch`
// follows it, or the popstate to this entry would look like a move to another page.
function deepened(next: PageQuery): void {
  const url = new URL(location.href);
  url.search = `${rawQuery(location.search).with('through', next.get('through'))}`;
  history.replaceState(history.state, '', url.href);
  query = parseQuery(location.search);
  shownSearch = location.search;
}

const loadOlder = (): void => poller.loadOlder();

const poller = createPoller({
  query,
  timer: { set: (fn, ms) => setTimeout(fn, ms), clear: (handle) => clearTimeout(handle as number) },
  visible,
  live: readLive(document.getElementById('live')?.textContent ?? null),
  list: inlined,
  projects: inlinedProjects,
  child: inlinedChild,
  history: inlinedHistory,
  build: ownBuild,
  answered: forgetReload,
  wantsList: shownPath === '/events',
  wantsProjects: shownPath === '/projects',
  // On the Ledger the open Child is asked for by the first round only when the page carried none.
  wantsChild: bootChild ?? openedOnLedger ?? undefined,
  wantsHistory: shownPath === '/',
  deepened,
  loadedOlder: announce,
});

// A page served without the token has no actions to offer: the server would refuse each of them.
const token = readToken(document);
const requests =
  token === null
    ? null
    : createRequests({
        token,
        timer: { set: (fn, ms) => setTimeout(fn, ms), clear: (handle) => clearTimeout(handle as number) },
        now: () => Date.now(),
        changed: () => draw(),
      });
const askRequest = (kind: RequestKind, target: string): void => void requests?.ask(kind, target);
const pauses = token === null ? null : createPauses({ token, now: () => Date.now(), live: () => poller.snapshot().live, changed: () => draw() });
const changePause = (action: PauseAction, project: string): void => void pauses?.change(action, project);

// The Child a reader's move has just opened on the Ledger, until its logs are on the page and drawn down. The
// Child's page arrives after the click, so the logs mount at a later draw; a live refresh or a page load never sets it.
let opening: string | null = null;
const OPENED_LOGS = 'main section[data-part="open-child"]';

// Whether the bar for a wait on a page is drawn; see `waitStarted`.
let barOn = false;

function draw(): void {
  if (!root) return;
  const snapshot = poller.snapshot();
  const at = clock(snapshot.updated);
  // The feed's links are built from `query`, so a change to it shows at the next draw.
  // An answer to a pause or resume is shown until the Live view catches up; the poller's own snapshot is left as it is.
  const shown = snapshot.live === null || pauses === null ? snapshot : { ...snapshot, live: pauses.apply(snapshot.live) };
  const view = pageView(shown, query, at, inForce, defaultLook, shownPath ?? ownPath(location.pathname));
  // A Child that is not there is the app's "no such page", as an address with no page is.
  const missing = shownPath === null || view.child?.kind === 'missing';
  if (shownPath !== null) document.title = view.title;
  // The same tree again: what did not change keeps its element, so focus, selection and open menus stay.
  render(
    missing ? (
      <>
        <Header header={view.header} notice={view.notice} updated={view.updated} onLook={chooseLook} onTheme={chooseTheme} />
        <MissingMain {...noSuchPage(location.pathname)} />
        <Progress on={barOn} />
      </>
    ) : (
      <Layout
        layout={shownPath === '/' ? ledgerLayout : shownPath === '/events' ? eventsLayout : shownPath === '/projects' ? projectsLayout : childLayout}
        values={{
          heading: view.child?.kind === 'view' ? view.child.view.heading : view.title,
          headingShown: view.child?.kind === 'view',
          current: view.current,
          header: view.header,
          notice: view.notice,
          updated: view.updated,
          onLook: chooseLook,
          onTheme: chooseTheme,
          onOlder: loadOlder,
          feed: view.feed,
          projects: view.projects,
          child: view.child,
          ledger: view.ledger,
          requests:
            requests !== null && pauses !== null && snapshot.live?.actions === true
              ? {
                  stages: requests.stages(),
                  aborts: requests.aborts(),
                  ask: askRequest,
                  pauses: { stages: pauses.stages(), lengths: pauses.lengths(), type: pauses.type, change: changePause },
                }
              : null,
          waiting: barOn,
        }}
      />
    ),
    root,
  );
  if (opening !== null) {
    const logs = root.querySelector<HTMLElement>(OPENED_LOGS);
    if (logs !== null) {
      opening = null;
      void foldOpen(logs);
    }
  }
}

function chooseLook(look: string): void {
  remember({ look });
  inForce = { ...inForce, look };
  applyToRoot(rootAttributes(inForce));
  // The choice is now the reader's own, so the link's `look` no longer speaks for this visit.
  if (query.get('look') !== null) {
    // Whole, not as a path: a path of `//host` read as an address would be another origin's.
    const url = new URL(location.href);
    url.search = `${rawQuery(location.search).with('look', null)}`;
    history.replaceState(history.state, '', url.href);
    query = parseQuery(location.search);
    shownSearch = location.search;
  }
  draw();
}

function chooseTheme(theme: Theme): void {
  remember({ theme });
  inForce = { ...inForce, theme };
  applyToRoot(rootAttributes(inForce));
  draw();
}

let lastActivity = Date.now();
let watching: ReturnType<typeof setInterval> | null = null;

function storedReload(): string | null {
  try {
    return sessionStorage.getItem(reloadKey);
  } catch {
    return null;
  }
}

// Once its own build has answered, a later update is a new build, not the same trouble again.
function forgetReload(): void {
  try {
    sessionStorage.removeItem(reloadKey);
  } catch {
    // nothing was stored that could hold the page back
  }
}

/** Reloads if the page is updated, nothing would be lost, and it has not already reloaded on this same build. */
function reload(trigger: Moment['trigger']): void {
  if (!poller.snapshot().updated) return;
  const typing = 'input:not([type=button],[type=checkbox],[type=radio],[type=submit]), textarea, select, [contenteditable]';
  const moment: Moment = {
    trigger,
    idleMs: Date.now() - lastActivity,
    typing: document.activeElement?.matches(typing) ?? false,
    menuOpen: document.querySelector('details[data-part="look"][open]') !== null,
  };
  if (!reloadNow(moment)) return;
  // Updated again on the very build it reloaded from means the server still cannot be read; reloading again would loop.
  // Known limit: behind a rolling deploy a reload can get the old build's HTML and the new build's answers, so the page stays as it is.
  if (reloadedBefore(storedReload(), ownBuild)) {
    if (watching !== null) clearInterval(watching);
    return;
  }
  try {
    sessionStorage.setItem(reloadKey, ownBuild ?? '');
  } catch {
    return; // without the entry the loop guard cannot hold, so the page stays rather than risk a loop
  }
  location.reload();
}

// The idle wait counts from the moment the page became updated; a check that finds a menu open or text typed tries again.
function watchForReload(): void {
  if (watching !== null) return;
  lastActivity = Date.now();
  watching = setInterval(() => reload('idle'), 1000);
}
for (const activity of ['keydown', 'pointerdown', 'input', 'wheel', 'scroll'])
  window.addEventListener(activity, () => (lastActivity = Date.now()), { capture: true, passive: true });
// A click the app handled in place is one the browser will not follow, so it is the app that moves on to the new build.
window.addEventListener('click', (event) => {
  if (event.defaultPrevented) reload('click');
});

let ticking: ReturnType<typeof setInterval> | null = null;
// Set while a click on a Slot card waits for the logs it opened to be drawn.
let revealPending = false;
// A reader who scrolls or moves focus before the logs arrive must not be pulled back by the late answer.
for (const type of ['wheel', 'touchstart', 'keydown', 'pointerdown']) addEventListener(type, () => (revealPending = false), { capture: true, passive: true });
poller.subscribe(() => {
  draw();
  revealOpenChild();
  if (poller.snapshot().updated) {
    tick(); // stops the clock's interval; ticking cannot change a frozen page
    watchForReload();
  }
});
draw();

const router = createRouter();
// A list's ETag is what the Live view names as its version, so a held page is current when they are equal.
// A Child has no version of its own in it: it is held for the version of the events it was asked at.
const versionOf = (path: PagePath): string | null =>
  poller.snapshot().live?.versions[path === '/projects' ? 'projects' : path === '/' ? 'history' : 'events'] ?? null;

/** The Child on show, as it is now, with the events' version it is current at; `null` on any other page. */
const shownChild = (): { answer: ChildAnswer; at: string | null } | null =>
  shownPath !== null && childId(shownPath) !== null && poller.snapshot().child !== null ? { answer: poller.snapshot().child!, at: poller.childSeenAt() } : null;

// The address the page on show is of; Back and Forward change `location` before the page follows it.
let shownSearch = location.search;

// The browser would restore the scroll before a page that was waited for is drawn, and clamp it to the page then on show.
history.scrollRestoration = 'manual';
// Each history entry is told apart by a key in its state, so Back can find where its page was left. A page left by
// Back or Forward cannot be written to (its entry is no longer the current one), so the positions are kept here too.
const newKey = (): string => Math.random().toString(36).slice(2);
const keyOf = (state: unknown): string | null => (state as { key?: string } | null)?.key ?? null;
const scrolls = new Map<string, number>();
let shownKey: string | null = keyOf(history.state) ?? newKey();
history.replaceState({ ...history.state, key: shownKey }, '');
// The position is also kept in the state, for a reload or Back across a page load. It is written as scrolling rests,
// not as the page goes: a state replaced while unloading is not kept. Not while the history is ahead of the page on
// show, when the current entry is another's.
const keepScroll = (): void => {
  if (keyOf(history.state) === shownKey) history.replaceState({ ...history.state, scroll: scrollY }, '');
};
let scrolling: ReturnType<typeof setTimeout> | undefined;
addEventListener('scroll', () => {
  clearTimeout(scrolling);
  scrolling = setTimeout(keepScroll, 150);
});

const BAR_MS = 300;
let moves = 0;
let barTimer: ReturnType<typeof setTimeout> | undefined;
// A second wait begun while one is running joins it, so the bar counts from the first.
function waitStarted(): void {
  if (barOn || barTimer !== undefined) return;
  barTimer = setTimeout(() => {
    barTimer = undefined;
    barOn = true;
    draw();
  }, BAR_MS);
}
function waitOver(): void {
  clearTimeout(barTimer);
  barTimer = undefined;
  if (!barOn) return;
  barOn = false;
  draw();
}

// The Ledger address the latest click is bound for, until it is shown.
let pending: string | null = null;

/** Takes back the move still on its way: it gets a new move number, so the old one never commits, and nothing is pushed. */
function undoMove(): void {
  moves++;
  pending = null;
  waitOver();
  // A close still moving runs backwards and its move finds the card back; one over the peek is undone by its own move.
  reverseClose();
  // Drops the open's fetch.
  router.cancel();
}

// The page drawn stays usable until the next is whole; then both appear in one draw. `href` is where a click pushes
// the history to; `null` is Back or Forward, which have already moved it. `undoes` is true only for a Running card's
// toggle; a repeat of any other link to the address on its way (a History row's, a tab's, Close) leaves that move to run.
async function moveTo(path: PagePath, search: string, href: string | null, revealing = false, undoes = false): Promise<void> {
  // The card's links are drawn from what is shown, so while a move that opens or closes a Child is still on its way, a
  // second click on the toggle names that same address again. It is the reader turning the Child back.
  if (href !== null && path === '/' && shownPath === '/' && pending === search && differsOnlyInOpenChild(parseQuery(shownSearch), parseQuery(search))) {
    if (undoes) undoMove();
    return;
  }
  const mine = ++moves;
  pending = href !== null && path === '/' ? search : null;
  revealPending = false;
  waitStarted();
  // From one tab of a Child's logs to another is the same page: what is known of it is held before it is asked for.
  const staying = path === shownPath ? shownChild() : null;
  if (staying !== null) router.remember(shownSearch, staying.answer, path, staying.at);
  const arrival = await router.navigate(search, versionOf(path), path);
  // A navigation put aside by a newer one leaves the wait to it.
  if (mine === moves) waitOver();
  if (arrival === null) return;
  // Undone while it was answered: the router's own check cannot see an undo that asked it for nothing.
  if (mine !== moves) return;
  // A list that could not be read is the browser's to try as an ordinary load; a Child that is not there is the app's to say.
  if (arrival.list.kind === 'refused' && !(childId(arrival.path) !== null && arrival.list.why === 'not-found')) {
    if (href === null) location.reload();
    else location.assign(href);
    return;
  }
  const wasOpen = shownPath === '/' ? openedChild(query) : null;
  const nowOpen = arrival.path === '/' ? openedChild(arrival.query) : null;
  // The logs of a Child this move closes draw up before anything is changed, as the draw removes them; a move off the
  // Ledger removes them with the page, undrawn. A newer move that began meanwhile has the page now.
  const closing =
    wasOpen !== null && arrival.path === '/' && nowOpen !== wasOpen
      ? root?.querySelector<HTMLElement>(OPENED_LOGS)
      : null;
  if (closing) {
    const undo = await foldClose(closing);
    if (mine !== moves) {
      undo();
      return;
    }
  }
  // As it is now, not as it was fetched: it may have been brought up to date since.
  if (shownPath !== null) {
    const child = shownChild();
    if (child !== null) router.remember(shownSearch, child.answer, shownPath, child.at);
    else {
      const leaving =
        shownPath === '/events'
          ? poller.snapshot().list
          : shownPath === '/projects'
            ? poller.snapshot().projects
            : shownPath === '/'
              ? poller.snapshot().history
              : null;
      if (leaving !== null) router.remember(shownSearch, leaving, shownPath);
    }
  }
  const leftAt = scrollY;
  if (shownKey !== null) scrolls.set(shownKey, leftAt);
  // Opening, closing or switching the Child open on the Ledger keeps the page where it is; any other pushed link starts at the top.
  const inPlace =
    href !== null && path === '/' && shownPath === '/' && search !== shownSearch && differsOnlyInOpenChild(parseQuery(shownSearch), parseQuery(search));
  if (href !== null && path === shownPath && search === shownSearch && keyOf(history.state) === shownKey) {
    // A link to the address already on show adds no entry, as a browser treats it; the entry on show keeps its key.
    if (shownKey !== null) scrolls.delete(shownKey);
    history.replaceState({ ...history.state, scroll: 0 }, '', href);
  } else if (href !== null) {
    keepScroll();
    shownKey = newKey();
    history.pushState({ key: shownKey }, '', href);
  } else {
    shownKey = keyOf(history.state);
  }
  shownSearch = search;
  pending = null;
  if (arrival.path !== shownPath) {
    requests?.leave();
    pauses?.leave();
  }
  opening = nowOpen !== wasOpen ? nowOpen : null;
  shownPath = arrival.path;
  query = arrival.query;
  const arrivedChild = childId(arrival.path);
  if (arrival.path === '/') poller.navigateHistory(arrival.query, arrival.list);
  else if (arrival.path === '/events') poller.navigate(arrival.query, arrival.list);
  else if (arrival.path === '/projects') poller.navigateProjects(arrival.list);
  else if (arrivedChild !== null) poller.navigateChild(arrivedChild, arrival.list);
  // A move between tabs of one Child brings the very same answer, which tells no one; the query is what changed.
  draw();
  if (revealing) {
    // The Child's facts are asked for as the page moves, so the logs are usually drawn by a later answer, not this draw.
    revealPending = true;
    revealOpenChild();
    return;
  }
  // So a screen reader announces the new page; the scroll is set below, not by the focus.
  root?.querySelector('h1')?.focus({ preventScroll: true });
  const wasAt = shownKey === null ? undefined : scrolls.get(shownKey);
  scrollTo(0, inPlace ? leftAt : href !== null ? 0 : (wasAt ?? history.state?.scroll ?? 0));
}

/** Brings the Running card a Slot card's click opened into view, and its logs into focus, once they are drawn; gives up if the Child cannot be shown. */
function revealOpenChild(): void {
  if (!revealPending) return;
  const logs = root?.querySelector('[data-part="open-child"]');
  if (!logs) {
    // An answer that drew no logs (not found, refused) is the end of the wait.
    if (poller.snapshot().child !== null) revealPending = false;
    return;
  }
  revealPending = false;
  // Focus is told not to scroll so the glide below is the only motion, and honours reduced motion.
  logs.querySelector<HTMLElement>('[data-log], [data-readable]')?.focus({ preventScroll: true });
  // The nearest `li` is the Running card (or its History row, once the Child has settled), so its run line stays in sight.
  (logs.closest('li') ?? logs).scrollIntoView({ block: 'start', behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'instant' : 'smooth' });
}

/** The page and query string of the address `target` is in a link to, if the app would move to it itself. */
function movingLink(target: EventTarget | null): { anchor: Element; path: PagePath; search: string } | null {
  // A page with no list has nothing to move to in place; its links load whole.
  const anchor = shownPath !== null && target instanceof Element ? target.closest('a[href]') : null;
  // The Look menu's entries are chosen by the header's own handler, which cancels the click; a fetch would never be used.
  if (anchor?.closest('[data-part="look"]')) return null;
  if (anchor === null || (anchor.getAttribute('target') ?? '_self') !== '_self' || anchor.hasAttribute('download')) return null;
  const moved = movedPage(anchor.getAttribute('href') ?? '', document.baseURI);
  return moved === null ? null : { anchor, ...moved };
}

const plain = (event: MouseEvent): boolean =>
  !event.defaultPrevented && event.button === 0 && !event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey;

// A plain click is the page's; a modified one still follows the link as the browser would.
root?.addEventListener('click', (event) => {
  if (!plain(event)) return;
  const link = movingLink(event.target);
  if (link === null) return;
  event.preventDefault();
  void moveTo(link.path, link.search, `${link.path}${link.search}`, link.anchor.closest('[data-part="slots"]') !== null, link.anchor.matches('a[data-toggle]'));
});

addEventListener('popstate', () => {
  // On a page with no list a popstate can only be a move within the document (a fragment): nothing to load.
  const path = pagePath(location.pathname);
  if (shownPath === null) return;
  if (path === null) {
    // The app only pushes addresses it draws, so one it does not draw is the server's.
    location.reload();
    return;
  }
  // Back or Forward to the page already on show (a quick Back then Forward, or a fragment move): nothing to fetch.
  if (path === shownPath && location.search === shownSearch) {
    router.cancel();
    // A leftover pending address would make the next toggle click read as an undo.
    pending = null;
  } else void moveTo(path, location.search, null);
});

const REST_MS = 80;
let resting: { anchor: Element; timer: ReturnType<typeof setTimeout> } | null = null;
const stopResting = (): void => {
  if (resting !== null) clearTimeout(resting.timer);
  resting = null;
};
root?.addEventListener('pointerover', (event) => {
  const link = movingLink(event.target);
  if (resting !== null && resting.anchor === link?.anchor) return;
  stopResting();
  if (link === null) return;
  resting = { anchor: link.anchor, timer: setTimeout(() => void router.prefetch(link.search, versionOf(link.path), link.path), REST_MS) };
});
root?.addEventListener('focusin', (event) => {
  const link = movingLink(event.target);
  if (link !== null) void router.prefetch(link.search, versionOf(link.path), link.path);
});
root?.addEventListener('pointerdown', (event) => {
  const link = plain(event) ? movingLink(event.target) : null;
  if (link !== null) void router.prefetch(link.search, versionOf(link.path), link.path);
});
root?.addEventListener('pointerout', (event) => {
  if (resting !== null && !(event.relatedTarget instanceof Node && resting.anchor.contains(event.relatedTarget))) stopResting();
});

// Ages and day headings move with the clock, not with answers; nothing is drawn while the page is hidden.
function tick(): void {
  if (ticking !== null) clearInterval(ticking);
  ticking = visible() && !poller.snapshot().updated ? setInterval(draw, 1000) : null;
}
tick();
document.addEventListener('visibilitychange', () => {
  tick();
  if (visible()) draw();
  else reload('hidden');
  poller.visibilityChanged();
});

// Left as the entry's state says when it was last on show, if it ever was: a reload, or Back across a page load.
function restoreScroll(): void {
  const was = history.state?.scroll;
  if (typeof was === 'number') scrollTo(0, was);
}

// Whatever fails in reading the answer must not leave the page on "Loading".
if (answer !== null) {
  answer
    .then((answered) => {
      poller.seedList(answered);
      restoreScroll();
    })
    .catch(() => poller.seedList({ kind: 'refused', why: 'unreadable' }))
    .finally(() => poller.start());
} else if (projectsAnswer !== null) {
  projectsAnswer
    .then((answered) => {
      poller.seedProjects(answered);
      restoreScroll();
    })
    .catch(() => poller.seedProjects({ kind: 'refused', why: 'unreadable' }))
    .finally(() => poller.start());
} else if (historyAnswer !== null) {
  historyAnswer
    .then((answered) => {
      poller.seedHistory(answered);
      restoreScroll();
    })
    .catch(() => poller.seedHistory({ kind: 'refused', why: 'unreadable' }))
    .finally(() => poller.start());
} else if (childAnswer !== null && bootChild !== null) {
  childAnswer
    .then((answered) => {
      poller.seedChild(bootChild, answered);
      restoreScroll();
    })
    .catch(() => poller.seedChild(bootChild, { kind: 'refused', why: 'unreadable' }))
    .finally(() => poller.start());
} else {
  restoreScroll();
  poller.start();
}
