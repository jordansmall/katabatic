import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { decodeEventsPage } from './meaning/events.ts';
import { decodeLive } from './meaning/live.ts';
import { parseQuery } from './meaning/query.ts';
import type { Snapshot } from './data/poller.ts';
import { childLoading, childRefused, eventsRefused, eventsUnavailable, historyLoading, historyRefused, ledgerLoading, ledgerNotShown, projectsLoading, updated } from './meaning/chrome.ts';
import { decodeChild } from './meaning/child.ts';
import { decodeProjects } from './meaning/projects.ts';
import { decodeHistory } from './meaning/history.ts';
import { ledgerView } from './meaning/ledger.ts';
import { historyView } from './meaning/history.ts';
import { pageView } from './view.ts';

const fixture = (name: string): any =>
  JSON.parse(readFileSync(new URL(`../../../../tests/fixtures/dashboard-api/${name}.json`, import.meta.url), 'utf8'));

const live = decodeLive(fixture('live'));
const page = decodeEventsPage(fixture('events'));
const query = parseQuery('');
const inForce = { look: 'ledger', theme: 'auto' } as const;

test('a page that knows no list yet says it is loading, under the header the Live view gives', () => {
  const snapshot: Snapshot = { live, list: null, projects: null, child: null, history: null, current: true, updated: false };
  const view = pageView(snapshot, query, 1_700_000_000, 1_700_000_000, inForce, 'ledger');
  assert.deepEqual(view.feed, { kind: 'sentence', text: 'Loading events.' });
  assert.equal(view.current, true);
  assert.equal(view.notice, null);
  assert.ok(view.header.age?.text.startsWith('Status written '));
});

test('a page that cannot reach the server keeps what it knew and says it is not current', () => {
  const snapshot: Snapshot = { live, list: { kind: 'page', page, etag: '"1"' }, projects: null, child: null, history: null, current: false, updated: false };
  const view = pageView(snapshot, query, 1_700_000_000, 1_700_000_000, inForce, 'ledger');
  assert.equal(view.current, false);
  assert.equal(view.notice, 'Not current: the Dashboard cannot be reached, so this is what was last known.');
  assert.equal(view.feed.kind, 'feed');
  assert.ok(view.header.age !== null);
});

test('the status age grows with the time since the Live view was heard, with no new answer', () => {
  const snapshot: Snapshot = { live, list: null, projects: null, child: null, history: null, current: true, updated: false };
  const at = (now: number) => pageView(snapshot, query, now, 1000, inForce, 'ledger').header.age?.text;
  assert.ok(at(1010) !== at(1070));
  assert.equal(at(1000), pageView(snapshot, query, 1000, 1000, inForce, 'ledger').header.age?.text);
});

test('a list the server refused is a sentence or an explanation, in place of the feed', () => {
  const view = (list: Snapshot['list']) => pageView({ live: null, list, projects: null, child: null, history: null, current: true, updated: false }, query, 0, 0, inForce, 'ledger').feed;
  assert.deepEqual(view({ kind: 'refused', why: 'failed' }), { kind: 'sentence', text: 'The events are not shown: the Dashboard did not answer.' });
  assert.equal(view({ kind: 'unavailable', why: 'missing' }).kind, 'explanation');
  assert.equal(pageView({ live: null, list: null, projects: null, child: null, history: null, current: true, updated: false }, query, 0, 0, inForce, 'ledger').header.age, null);
});

test('a page on an old build says it is updated, in place of not current, and keeps what it knew', () => {
  const snapshot: Snapshot = { live, list: { kind: 'page', page, etag: '"1"' }, projects: null, child: null, history: null, current: false, updated: true };
  const view = pageView(snapshot, query, 1_700_000_000, 1_700_000_000, inForce, 'ledger');
  assert.equal(view.updated, true);
  assert.equal(view.notice, updated);
  assert.equal(view.feed.kind, 'feed');
  assert.equal(pageView({ ...snapshot, current: true, updated: false }, query, 0, 0, inForce, 'ledger').updated, false);
});

test('an updated page that never had a list does not say it is loading', () => {
  const snapshot: Snapshot = { live: null, list: null, projects: null, child: null, history: null, current: true, updated: true };
  const view = pageView(snapshot, query, 0, 0, inForce, 'ledger');
  assert.equal(view.notice, updated);
  assert.deepEqual(view.feed, { kind: 'sentence', text: eventsRefused('unreadable') });
});

test('a page at an address with no page marks no nav entry current and keeps the Look links at that address', () => {
  const snapshot: Snapshot = { live, list: null, projects: null, child: null, history: null, current: true, updated: false };
  const view = pageView(snapshot, query, 1_700_000_000, 1_700_000_000, inForce, 'ledger', '/no/such/page');
  assert.deepEqual(
    view.header.nav.map((link) => link.current),
    [false, false, false],
  );
  assert.ok(view.header.look.entries.every((entry) => entry.href.startsWith('/no/such/page')));
});

const more = decodeProjects(fixture('projects'));

test('the Projects page draws a card for each Project in the Live view, with the Projects nav entry current', () => {
  const snapshot: Snapshot = { live, list: null, projects: { kind: 'page', more, etag: '"1"' }, child: null, history: null, current: true, updated: false };
  const view = pageView(snapshot, query, 1_700_000_000, 1_700_000_000, inForce, 'ledger', '/projects');
  assert.equal(view.projects?.kind, 'view');
  assert.deepEqual(
    view.projects?.kind === 'view' && view.projects.view.kind === 'cards' && view.projects.view.cards.map((card) => card.name),
    live.projects.map((project) => project.name),
  );
  assert.deepEqual(view.header.nav.map((link) => link.current), [false, true, false]);
});

test('the Projects page without a Live view says it is loading; one whose facts failed still draws the cards', () => {
  const none: Snapshot = { live: null, list: null, projects: null, child: null, history: null, current: true, updated: false };
  assert.deepEqual(pageView(none, query, 0, 0, inForce, 'ledger', '/projects').projects, { kind: 'sentence', text: projectsLoading });
  const failed: Snapshot = { live, list: null, projects: { kind: 'refused', why: 'failed' }, child: null, history: null, current: false, updated: false };
  assert.equal(pageView(failed, query, 0, 0, inForce, 'ledger', '/projects').projects?.kind, 'view');
  assert.equal(pageView(failed, query, 0, 0, inForce, 'ledger', '/projects').current, false);
});

const child = decodeChild(fixture('child.running'));

test('a Child page draws the Child it is of, under a header with no nav entry current, and is titled by it', () => {
  const snapshot: Snapshot = { live, list: null, projects: null, child: { kind: 'page', child, etag: '"1"' }, history: null, current: true, updated: false };
  const at = `/child/${child.id}`;
  const view = pageView(snapshot, parseQuery('?theme=dark'), (child.started ?? 0) + 90, child.started ?? 0, inForce, 'ledger', at);
  assert.equal(view.child?.kind, 'view');
  assert.equal(view.child?.kind === 'view' && view.child.view.logs.tabs.find((tab) => tab.current)?.href, `${at}?theme=dark&tab=0`);
  assert.equal(view.title, `Child ${child.number} of ${child.project}`);
  assert.deepEqual(view.header.nav.map((link) => link.current), [false, false, false]);
  // Its theme is read from storage, so a link of the Look menu carries none.
  assert.ok(view.header.look.entries.every((entry) => !entry.href.includes('theme=')));
  assert.equal(pageView(snapshot, query, 0, 0, inForce, 'ledger', '/events').child, null);
});

test('a Child page that has no Child yet says it is loading, one that is not found is missing, and one refused says why', () => {
  const at = '/child/abc';
  const view = (answer: Snapshot['child'], updatedPage = false) => pageView({ live, list: null, projects: null, child: answer, history: null, current: true, updated: updatedPage }, query, 0, 0, inForce, 'ledger', at);
  assert.deepEqual(view(null).child, { kind: 'sentence', text: childLoading });
  assert.equal(view(null).title, 'Child');
  assert.deepEqual(view({ kind: 'refused', why: 'not-found' }).child, { kind: 'missing' });
  // The app's no-such-page is titled so, as the server titled the 404.
  assert.equal(view({ kind: 'refused', why: 'not-found' }).title, 'Not found');
  assert.deepEqual(view({ kind: 'refused', why: 'failed' }).child, { kind: 'sentence', text: childRefused('failed') });
  assert.deepEqual(view({ kind: 'refused', why: 'unreadable' }).child, { kind: 'sentence', text: childRefused('unreadable') });
  // An updated page asks for nothing more, so a Child it never got would stay "loading" for good.
  assert.deepEqual(view(null, true).child, { kind: 'sentence', text: childRefused('unreadable') });
});

const history = decodeHistory(fixture('history'));

test('the Ledger page draws the Live view and History, titled and headed Katabatic, with its nav entry current and moved', () => {
  const snapshot: Snapshot = { live, list: null, projects: null, child: null, history: { kind: 'page', page: history, etag: '"1"' }, current: true, updated: false };
  const withLook = parseQuery('?look=nord&theme=dark&before=x');
  const view = pageView(snapshot, withLook, 1_700_000_000, 1_700_000_000, { look: 'nord', theme: 'dark' }, 'ledger', '/');
  assert.equal(view.title, 'Katabatic');
  assert.deepEqual(view.ledger, {
    ledger: { kind: 'view', view: ledgerView(live, withLook, 1_700_000_000) },
    history: { kind: 'view', view: historyView(history, withLook, 1_700_000_000) },
    open: null,
  });
  assert.deepEqual(view.header.nav.map((link) => link.current), [true, false, false]);
  // The app's own Ledger reads its look and theme from storage, as the Events page does.
  assert.equal(view.header.nav[0]?.href, '/');
  assert.ok(view.header.look.entries.every((entry) => !entry.href.includes('theme=')));
  assert.equal(pageView(snapshot, query, 0, 0, inForce, 'ledger', '/events').ledger, null);
});

test('a Ledger page without its parts says each is loading; History that was refused or is unavailable says so in its place', () => {
  const view = (snapshot: Partial<Snapshot>) =>
    pageView({ live: null, list: null, projects: null, child: null, history: null, current: true, updated: false, ...snapshot }, query, 0, 0, inForce, 'ledger', '/').ledger;
  assert.deepEqual(view({}), { ledger: { kind: 'sentence', text: ledgerLoading }, history: { kind: 'sentence', text: historyLoading }, open: null });
  assert.deepEqual(view({ updated: true }), {
    ledger: { kind: 'sentence', text: ledgerNotShown },
    history: { kind: 'sentence', text: historyRefused('unreadable') },
    open: null,
  });
  assert.deepEqual(view({ live, history: { kind: 'refused', why: 'failed' } })?.history, { kind: 'sentence', text: historyRefused('failed') });
  assert.deepEqual(view({ live, history: { kind: 'unavailable', why: 'missing' } })?.history, { kind: 'explanation', explanation: eventsUnavailable('missing') });
  assert.equal(view({ live })?.ledger.kind, 'view');
});

test('the nav link to the Ledger is the app\'s own whether or not the Dashboard offers actions', () => {
  const none = { live: null, list: null, projects: null, child: null, history: null, current: true, updated: false } as Snapshot;
  const inNord = { look: 'nord', theme: 'dark' } as const;
  const hrefOf = (snapshot: Snapshot) => pageView(snapshot, query, 0, 0, inNord, 'ledger', '/events').header.nav[0]?.href;
  assert.equal(hrefOf({ ...none, live: { ...live, actions: true } }), '/');
  assert.equal(hrefOf({ ...none, live: { ...live, actions: false } }), '/');
  assert.equal(hrefOf(none), '/');
});

test('the Ledger with open naming the Child it holds carries that Child\'s logs, closing back to the Ledger', () => {
  const snapshot: Snapshot = { live, list: null, projects: null, child: { kind: 'page', child, etag: '"1"' }, history: null, current: true, updated: false };
  const view = pageView(snapshot, parseQuery(`?open=${child.id}&tab=1`), 0, 0, inForce, 'ledger', '/');
  assert.equal(view.ledger?.open?.close?.href, '/');
  assert.equal(view.child, null);
});

test('the Ledger opens no Child for an open that is unknown, another Child, not plain, or not answered', () => {
  const at = (open: string, answer: Snapshot['child']) =>
    pageView({ live, list: null, projects: null, child: answer, history: null, current: true, updated: false }, parseQuery(`?open=${open}`), 0, 0, inForce, 'ledger', '/');
  const page: Snapshot['child'] = { kind: 'page', child, etag: '"1"' };
  const unknown = at('nope', { kind: 'refused', why: 'not-found' });
  assert.equal(unknown.ledger?.open, null);
  assert.equal(unknown.child, null);
  assert.equal(at('other', page).ledger?.open, null);
  assert.equal(at('a%2Fb', page).ledger?.open, null);
  assert.equal(at(child.id, null).ledger?.open, null);
  assert.equal(at(child.id, { kind: 'refused', why: 'failed' }).ledger?.open, null);
});

test('a History row opens its Child, unless a Running card already has it open', () => {
  const raw = fixture('history');
  const first = raw.rows.find((row: any) => row.row === 'child');
  const rows = [{ ...first, id: child.id }];
  const page = decodeHistory({ ...raw, rows });
  const at = (open: string, running: boolean) =>
    pageView(
      { live: running ? live : null, list: null, projects: null, child: null, history: { kind: 'page', page, etag: '"1"' }, current: true, updated: false },
      parseQuery(`?open=${open}`),
      1_700_000_000,
      1_700_000_000,
      inForce,
      'ledger',
      '/',
    ).ledger?.history;
  const link = (shown: ReturnType<typeof at>) => (shown?.kind === 'view' ? (shown.view.days[0]?.rows[0] as any).work.log.shown : null);
  assert.equal(link(at(child.id, false)), true);
  assert.equal(link(at(child.id, true)), false);
});
