import { render } from 'preact';
import { applyToRoot, remember, remembered } from './data/appearance.ts';
import { freezable } from './data/clock.ts';
import { loadEvents, readEvents } from './data/feed.ts';
import { readLive } from './data/live.ts';
import { createPoller, type Snapshot } from './data/poller.ts';
import { appearance, rootAttributes, type Theme } from './meaning/appearance.ts';
import { parseQuery, rawQuery } from './meaning/query.ts';
import { EventsMain } from './presentation/events.tsx';
import { Header } from './presentation/header.tsx';
import { pageView } from './view.ts';

const root = document.getElementById('app');
let query = parseQuery(location.search);
// The list the page was served with; only when it carries none this build can read is it asked for, before anything
// draws, so the answer is on its way while the header is drawn.
const eventsBlock = document.getElementById('events');
const inlined = readEvents(eventsBlock?.textContent ?? null, eventsBlock?.dataset.etag ?? null);
const answer = inlined === null ? loadEvents(query) : null;

const defaultLook = document.documentElement.dataset.defaultLook ?? 'ledger';
// The first-frame script has already put this on the root element, from the same inputs.
let inForce = appearance(query.get('look'), remembered(), defaultLook);
const now = (): number => Date.now() / 1000;
// Once the page is updated its figures stop where they were, so they are not mistaken for live ones.
const clock = freezable(now);
const visible = (): boolean => document.visibilityState === 'visible';

const poller = createPoller({
  query,
  timer: { set: (fn, ms) => setTimeout(fn, ms), clear: (handle) => clearTimeout(handle as number) },
  visible,
  live: readLive(document.getElementById('live')?.textContent ?? null),
  list: inlined,
  build: document.documentElement.dataset.build ?? null,
});

// The status age in a Live view is the server's as of when it was sent, so it is aged from when it came.
let heard = now();
let heardLive: Snapshot['live'] = poller.snapshot().live;

function draw(): void {
  if (!root) return;
  const snapshot = poller.snapshot();
  const at = clock(snapshot.updated);
  if (snapshot.live !== heardLive) {
    heardLive = snapshot.live;
    heard = at;
  }
  // The feed's links are built from `query`, so a change to it shows at the next draw.
  const view = pageView(snapshot, query, at, heard, inForce, defaultLook);
  // The same tree again: what did not change keeps its element, so focus, selection and open menus stay.
  render(
    <>
      <Header header={view.header} notice={view.notice} updated={view.updated} onLook={chooseLook} onTheme={chooseTheme} />
      <EventsMain feed={view.feed} current={view.current} />
    </>,
    root,
  );
}

function chooseLook(look: string): void {
  remember({ look });
  inForce = { ...inForce, look };
  applyToRoot(rootAttributes(inForce));
  // The choice is now the reader's own, so the link's `look` no longer speaks for this visit.
  if (query.get('look') !== null) {
    history.replaceState(history.state, '', `${location.pathname}${rawQuery(location.search).with('look', null)}`);
    query = parseQuery(location.search);
  }
  draw();
}

function chooseTheme(theme: Theme): void {
  remember({ theme });
  inForce = { ...inForce, theme };
  applyToRoot(rootAttributes(inForce));
  draw();
}

poller.subscribe(() => {
  draw();
  if (poller.snapshot().updated) tick(); // stops the clock's interval; ticking cannot change a frozen page
});
draw();

// Ages and day headings move with the clock, not with answers; nothing is drawn while the page is hidden.
let ticking: ReturnType<typeof setInterval> | null = null;
function tick(): void {
  if (ticking !== null) clearInterval(ticking);
  ticking = visible() && !poller.snapshot().updated ? setInterval(draw, 1000) : null;
}
tick();
document.addEventListener('visibilitychange', () => {
  tick();
  if (visible()) draw();
  poller.visibilityChanged();
});

// Whatever fails in reading the answer must not leave the page on "Loading".
if (answer === null) poller.start();
else {
  answer
    .then((answered) => poller.seedList(answered))
    .catch(() => poller.seedList({ kind: 'refused', why: 'unreadable' }))
    .finally(() => poller.start());
}
