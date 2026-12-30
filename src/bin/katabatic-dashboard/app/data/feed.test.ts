import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { parseQuery } from '../meaning/query.ts';
import { feedUrl, loadEvents, type Fetch } from './feed.ts';

const golden = (): unknown =>
  JSON.parse(
    readFileSync(new URL('../../../../../tests/fixtures/dashboard-api/events.json', import.meta.url), 'utf8'),
  );

const answering = (status: number, body: unknown): Fetch => async () => ({ status, json: async () => body });

test('the feed asks for the page own parameters and for nothing else', () => {
  assert.equal(feedUrl(parseQuery('')), '/api/v0/events');
  assert.equal(
    feedUrl(parseQuery('?look=nord&theme=dark&tz=60&project=a&kind=b&routine=1&before=x&size=5&live=off')),
    '/api/v0/events?project=a&kind=b&routine=1&before=x&size=5',
  );
  // As received: nothing is decoded or re-encoded on the way.
  assert.equal(feedUrl(parseQuery('?project=%zz&size')), '/api/v0/events?project=%zz&size');
});

test('the feed asks as soon as it is told to, with the URL it was given', async () => {
  const asked: string[] = [];
  await loadEvents(parseQuery('?size=3'), async (url) => {
    asked.push(url);
    return { status: 200, json: async () => golden() };
  });
  assert.deepEqual(asked, ['/api/v0/events?size=3']);
});

test('a good answer is the decoded page', async () => {
  const answer = await loadEvents(parseQuery(''), answering(200, golden()));
  assert.equal(answer.kind, 'page');
  assert.equal(answer.kind === 'page' && answer.page.size, 100);
});

test('a 503 is the reason the Events database cannot be read', async () => {
  const answer = await loadEvents(parseQuery(''), answering(503, { unavailable: 'missing' }));
  assert.deepEqual(answer, { kind: 'unavailable', why: 'missing' });
});

test('a changed shape is refused, never half drawn', async () => {
  const changed: any = golden();
  delete changed.events.find((entry: any) => entry.kind === 'waiting-on-ci').at;
  assert.deepEqual(await loadEvents(parseQuery(''), answering(200, changed)), { kind: 'refused', why: 'unreadable' });
  assert.deepEqual(await loadEvents(parseQuery(''), answering(200, { events: 'x' })), { kind: 'refused', why: 'unreadable' });
  assert.deepEqual(await loadEvents(parseQuery(''), answering(503, { unavailable: 'gone' })), {
    kind: 'refused',
    why: 'unreadable',
  });
});

test('an answer that is not JSON, another status, or no answer at all is refused', async () => {
  const notJson: Fetch = async () => ({ status: 200, json: async () => JSON.parse('<html>') });
  assert.deepEqual(await loadEvents(parseQuery(''), notJson), { kind: 'refused', why: 'unreadable' });
  assert.deepEqual(await loadEvents(parseQuery(''), answering(500, {})), { kind: 'refused', why: 'failed' });
  const offline: Fetch = async () => {
    throw new TypeError('Failed to fetch');
  };
  assert.deepEqual(await loadEvents(parseQuery(''), offline), { kind: 'refused', why: 'failed' });
});
