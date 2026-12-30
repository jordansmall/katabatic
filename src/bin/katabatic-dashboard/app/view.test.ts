import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { decodeEventsPage } from './meaning/events.ts';
import { decodeLive } from './meaning/live.ts';
import { parseQuery } from './meaning/query.ts';
import type { Snapshot } from './data/poller.ts';
import { eventsRefused, updated } from './meaning/chrome.ts';
import { pageView } from './view.ts';

const fixture = (name: string): any =>
  JSON.parse(readFileSync(new URL(`../../../../tests/fixtures/dashboard-api/${name}.json`, import.meta.url), 'utf8'));

const live = decodeLive(fixture('live'));
const page = decodeEventsPage(fixture('events'));
const query = parseQuery('');
const inForce = { look: 'ledger', theme: 'auto' } as const;

test('a page that knows no list yet says it is loading, under the header the Live view gives', () => {
  const snapshot: Snapshot = { live, list: null, current: true, updated: false };
  const view = pageView(snapshot, query, 1_700_000_000, 1_700_000_000, inForce, 'ledger');
  assert.deepEqual(view.feed, { kind: 'sentence', text: 'Loading events.' });
  assert.equal(view.current, true);
  assert.equal(view.notice, null);
  assert.ok(view.header.age?.text.startsWith('Status written '));
});

test('a page that cannot reach the server keeps what it knew and says it is not current', () => {
  const snapshot: Snapshot = { live, list: { kind: 'page', page, etag: '"1"' }, current: false, updated: false };
  const view = pageView(snapshot, query, 1_700_000_000, 1_700_000_000, inForce, 'ledger');
  assert.equal(view.current, false);
  assert.equal(view.notice, 'Not current: the Dashboard cannot be reached, so this is what was last known.');
  assert.equal(view.feed.kind, 'feed');
  assert.ok(view.header.age !== null);
});

test('the status age grows with the time since the Live view was heard, with no new answer', () => {
  const snapshot: Snapshot = { live, list: null, current: true, updated: false };
  const at = (now: number) => pageView(snapshot, query, now, 1000, inForce, 'ledger').header.age?.text;
  assert.ok(at(1010) !== at(1070));
  assert.equal(at(1000), pageView(snapshot, query, 1000, 1000, inForce, 'ledger').header.age?.text);
});

test('a list the server refused is a sentence or an explanation, in place of the feed', () => {
  const view = (list: Snapshot['list']) => pageView({ live: null, list, current: true, updated: false }, query, 0, 0, inForce, 'ledger').feed;
  assert.deepEqual(view({ kind: 'refused', why: 'failed' }), { kind: 'sentence', text: 'The events are not shown: the Dashboard did not answer.' });
  assert.equal(view({ kind: 'unavailable', why: 'missing' }).kind, 'explanation');
  assert.equal(pageView({ live: null, list: null, current: true, updated: false }, query, 0, 0, inForce, 'ledger').header.age, null);
});

test('a page on an old build says it is updated, in place of not current, and keeps what it knew', () => {
  const snapshot: Snapshot = { live, list: { kind: 'page', page, etag: '"1"' }, current: false, updated: true };
  const view = pageView(snapshot, query, 1_700_000_000, 1_700_000_000, inForce, 'ledger');
  assert.equal(view.updated, true);
  assert.equal(view.notice, updated);
  assert.equal(view.feed.kind, 'feed');
  assert.equal(pageView({ ...snapshot, current: true, updated: false }, query, 0, 0, inForce, 'ledger').updated, false);
});

test('an updated page that never had a list does not say it is loading', () => {
  const snapshot: Snapshot = { live: null, list: null, current: true, updated: true };
  const view = pageView(snapshot, query, 0, 0, inForce, 'ledger');
  assert.equal(view.notice, updated);
  assert.deepEqual(view.feed, { kind: 'sentence', text: eventsRefused('unreadable') });
});

test('a page at an address with no page marks no nav entry current and keeps the Look links at that address', () => {
  const snapshot: Snapshot = { live, list: null, current: true, updated: false };
  const view = pageView(snapshot, query, 1_700_000_000, 1_700_000_000, inForce, 'ledger', '/no/such/page');
  assert.deepEqual(
    view.header.nav.map((link) => link.current),
    [false, false, false],
  );
  assert.ok(view.header.look.entries.every((entry) => entry.href.startsWith('/no/such/page')));
});
