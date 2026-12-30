import { render } from 'preact';
import { loadEvents, type FeedAnswer } from './data/feed.ts';
import { readLive } from './data/live.ts';
import { eventsLoading, eventsRefused, eventsUnavailable, pageHeader } from './meaning/chrome.ts';
import { eventsView } from './meaning/events-page.ts';
import { parseQuery } from './meaning/query.ts';
import { EventsMain, type Feed } from './presentation/events.tsx';
import { Header } from './presentation/header.tsx';

const root = document.getElementById('app');
const query = parseQuery(location.search);
// Asked for before anything draws, so the answer is on its way while the header is drawn.
const answer = loadEvents(query);

const live = readLive(document.getElementById('live')?.textContent ?? null);
const defaultLook = document.documentElement.dataset.defaultLook;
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

function draw(feed: Feed): void {
  if (!root) return;
  const header = pageHeader('/events', query, live?.status ?? null, now(), undefined, 'events', defaultLook);
  render(
    <>
      <Header header={header} />
      <EventsMain feed={feed} />
    </>,
    root,
  );
}

draw({ kind: 'sentence', text: eventsLoading });
// Whatever fails in reading the answer must not leave the page on "Loading".
void answer
  .then((answered) => draw(feedOf(answered)))
  .catch(() => draw({ kind: 'sentence', text: eventsRefused('unreadable') }));
