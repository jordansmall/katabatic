import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { parseQuery } from '../meaning/query.ts';
import { feedUrl, loadEvents, readEvents, type Fetch } from './feed.ts';

const golden = (): unknown =>
  JSON.parse(
    readFileSync(new URL('../../../../../tests/fixtures/dashboard-api/events.json', import.meta.url), 'utf8'),
  );

const answering = (status: number, body: unknown): Fetch => async () => ({ status, headers: { get: () => null }, json: async () => body });

test('the feed asks for the page own parameters and for nothing else', () => {
  assert.equal(feedUrl(parseQuery('')), '/api/v0/events');
  assert.equal(
    feedUrl(parseQuery('?look=nord&theme=dark&tz=60&project=a&kind=b&routine=1&before=x&through=y&size=5&live=off')),
    '/api/v0/events?project=a&kind=b&routine=1&before=x&through=y&size=5',
  );
  // As received: nothing is decoded or re-encoded on the way.
  assert.equal(feedUrl(parseQuery('?project=%zz&size')), '/api/v0/events?project=%zz&size');
});

test('the feed asks as soon as it is told to, with the URL it was given', async () => {
  const asked: string[] = [];
  await loadEvents(parseQuery('?size=3'), undefined, async (url) => {
    asked.push(url);
    return { status: 200, headers: { get: () => null }, json: async () => golden() };
  });
  assert.deepEqual(asked, ['/api/v0/events?size=3']);
});

test('a good answer is the decoded page', async () => {
  const answer = await loadEvents(parseQuery(''), undefined, answering(200, golden()));
  assert.equal(answer.kind, 'page');
  assert.equal(answer.kind === 'page' && answer.page.size, 100);
});

test('a 503 is the reason the Events database cannot be read', async () => {
  const answer = await loadEvents(parseQuery(''), undefined, answering(503, { unavailable: 'missing' }));
  assert.deepEqual(answer, { kind: 'unavailable', why: 'missing', build: null });
});

test('a changed shape is refused, never half drawn', async () => {
  const changed: any = golden();
  delete changed.events.find((entry: any) => entry.kind === 'waiting-on-ci').at;
  assert.deepEqual(await loadEvents(parseQuery(''), undefined, answering(200, changed)), { kind: 'refused', why: 'unreadable', build: null });
  assert.deepEqual(await loadEvents(parseQuery(''), undefined, answering(200, { events: 'x' })), { kind: 'refused', why: 'unreadable', build: null });
  assert.deepEqual(await loadEvents(parseQuery(''), undefined, answering(503, { unavailable: 'gone' })), {
    kind: 'refused',
    why: 'unreadable',
    build: null,
  });
});

test('an answer that is not JSON, another status, or no answer at all is refused', async () => {
  const notJson: Fetch = async () => ({ status: 200, headers: { get: () => null }, json: async () => JSON.parse('<html>') });
  assert.deepEqual(await loadEvents(parseQuery(''), undefined, notJson), { kind: 'refused', why: 'unreadable', build: null });
  assert.deepEqual(await loadEvents(parseQuery(''), undefined, answering(500, {})), { kind: 'refused', why: 'failed', build: null });
  const offline: Fetch = async () => {
    throw new TypeError('Failed to fetch');
  };
  assert.deepEqual(await loadEvents(parseQuery(''), undefined, offline), { kind: 'refused', why: 'failed', build: null });
});

test('the list is asked for conditionally, and the answer carries the version it has', async () => {
  const sent: Array<Record<string, string> | undefined> = [];
  const get: Fetch = async (_url, init) => {
    sent.push(init?.headers);
    return { status: 200, headers: { get: (name) => (name.toLowerCase() === 'etag' ? '"v2"' : null) }, json: async () => golden() };
  };
  const answer = await loadEvents(parseQuery(''), '"v1"', get);
  assert.deepEqual(sent, [{ 'If-None-Match': '"v1"' }]);
  assert.equal(answer.kind === 'page' && answer.etag, '"v2"');
  await loadEvents(parseQuery(''), undefined, get);
  assert.equal(sent[1]?.['If-None-Match'], undefined);
});

test('a 304 means the list is still the version it was asked about, whatever the body', async () => {
  const unchanged: Fetch = async () => ({ status: 304, headers: { get: () => null }, json: async () => JSON.parse('') });
  assert.deepEqual(await loadEvents(parseQuery(''), '"v1"', unchanged), { kind: 'same', build: null });
  // Unasked, a 304 is not an answer it can use.
  assert.deepEqual(await loadEvents(parseQuery(''), undefined, unchanged), { kind: 'refused', why: 'failed', build: null });
});

const withBuild = (build: string | null, status: number, body: unknown): Fetch => async () => ({
  status,
  headers: { get: (name) => (name.toLowerCase() === 'x-katabatic-build' ? build : null) },
  json: async () => body,
});

test('every answer names the build that gave it, null when it named none', async () => {
  const query = parseQuery('');
  assert.equal((await loadEvents(query, undefined, withBuild('b1', 200, golden()))).build, 'b1');
  assert.equal((await loadEvents(query, undefined, withBuild('b2', 503, { unavailable: 'missing' }))).build, 'b2');
  assert.equal((await loadEvents(query, '"v1"', withBuild('b3', 304, null))).build, 'b3');
  assert.deepEqual(await loadEvents(query, undefined, withBuild('b4', 500, {})), { kind: 'refused', why: 'failed', build: 'b4' });
  assert.deepEqual(await loadEvents(query, undefined, withBuild('b5', 200, { events: 'x' })), {
    kind: 'refused',
    why: 'unreadable',
    build: 'b5',
  });
  assert.equal((await loadEvents(query, undefined, withBuild(null, 200, golden()))).build, null);
  const offline: Fetch = async () => {
    throw new TypeError('Failed to fetch');
  };
  assert.deepEqual(await loadEvents(query, undefined, offline), { kind: 'refused', why: 'failed', build: null });
});

test('the inlined list is the decoded page with the version the server named for it', () => {
  const text = JSON.stringify(golden());
  const answer = readEvents(text, '"list-1"');
  assert.equal(answer?.kind === 'page' && answer.page.size, 100);
  assert.equal(answer?.kind === 'page' && answer.etag, '"list-1"');
  const unnamed = readEvents(text, null);
  assert.equal(unnamed?.kind === 'page' && unnamed.etag, null);
});

test('an inlined list that is missing, not JSON or of another shape is none', () => {
  assert.equal(readEvents(null, null), null);
  assert.equal(readEvents('<html>', '"x"'), null);
  assert.equal(readEvents('{"events":"x"}', '"x"'), null);
});
