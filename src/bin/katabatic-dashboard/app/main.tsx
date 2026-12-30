import { render } from 'preact';
import { applyToRoot, remember, remembered } from './data/appearance.ts';
import { loadEvents, type FeedAnswer } from './data/feed.ts';
import { readLive } from './data/live.ts';
import { appearance, rootAttributes, type Theme } from './meaning/appearance.ts';
import { eventsLoading, eventsRefused, eventsUnavailable, pageHeader } from './meaning/chrome.ts';
import { eventsView } from './meaning/events-page.ts';
import { parseQuery, rawQuery } from './meaning/query.ts';
import { EventsMain, type Feed } from './presentation/events.tsx';
import { Header } from './presentation/header.tsx';

const root = document.getElementById('app');
let query = parseQuery(location.search);
// Asked for before anything draws, so the answer is on its way while the header is drawn.
const answer = loadEvents(query);

const live = readLive(document.getElementById('live')?.textContent ?? null);
const defaultLook = document.documentElement.dataset.defaultLook ?? 'ledger';
// The first-frame script has already put this on the root element, from the same inputs.
let inForce = appearance(query.get('look'), remembered(), defaultLook);
const now = (): number => Date.now() / 1000;

const feedOf = (answered: FeedAnswer): Feed => {
  switch (answered.kind) {
    case 'page':
      return { kind: 'feed', view: eventsView(answered.page, query, now()) };
    case 'unavailable':
      return { kind: 'explanation', explanation: eventsUnavailable(answered.why) };
    case 'refused':
      return { kind: 'sentence', text: eventsRefused(answered.why) };
  }
};

const loading: Feed = { kind: 'sentence', text: eventsLoading };
// The feed's links are built from `query`, so a change to it draws the answer again.
let feed: Feed = loading;
let answered: FeedAnswer | null = null;

function draw(): void {
  if (!root) return;
  const header = pageHeader('/events', query, live?.status ?? null, now(), undefined, 'events', inForce, defaultLook);
  render(
    <>
      <Header header={header} onLook={chooseLook} onTheme={chooseTheme} />
      <EventsMain feed={feed} />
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
    if (answered !== null) feed = feedOf(answered);
  }
  draw();
}

function chooseTheme(theme: Theme): void {
  remember({ theme });
  inForce = { ...inForce, theme };
  applyToRoot(rootAttributes(inForce));
  draw();
}

draw();
// Whatever fails in reading the answer must not leave the page on "Loading".
void answer
  .then((got) => {
    answered = got;
    feed = feedOf(got);
    draw();
  })
  .catch(() => {
    feed = { kind: 'sentence', text: eventsRefused('unreadable') };
    draw();
  });
