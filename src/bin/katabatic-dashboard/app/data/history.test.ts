import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { parseQuery } from '../meaning/query.ts';
import type { Fetch } from './fetch.ts';
import { historyUrl, loadHistory, readHistory } from './history.ts';

const golden = (): any =>
  JSON.parse(readFileSync(new URL('../../../../../tests/fixtures/dashboard-api/history.json', import.meta.url), 'utf8'));

const answering = (status: number, body: unknown, etag: string | null = null): Fetch => async () => ({
  status,
  headers: { get: (name: string) => (name.toLowerCase() === 'etag' ? etag : null) },
  json: async () => body,
});

test('History asks for the page own parameters and for nothing else', () => {
  assert.equal(historyUrl(parseQuery('')), '/api/v0/history');
  assert.equal(
    historyUrl(parseQuery('?look=nord&theme=dark&tz=60&project=a&failed=1&before=x&through=y&size=5&live=off&kind=k&open=z')),
    '/api/v0/history?project=a&failed=1&before=x&through=y&size=5',
  );
  // As received: nothing is decoded or re-encoded on the way.
  assert.equal(historyUrl(parseQuery('?project=%zz&size')), '/api/v0/history?project=%zz&size');
});

test('History asks as soon as it is told to, naming the version it holds', async () => {
  const asked: Array<[string, unknown]> = [];
  const get: Fetch = async (url, init) => {
    asked.push([url, init?.headers]);
    return { status: 200, headers: { get: () => '"h1"' }, json: async () => golden() };
  };
  const answer = await loadHistory(parseQuery('?failed=1'), '"h0"', get);
  assert.deepEqual(asked, [['/api/v0/history?failed=1', { 'If-None-Match': '"h0"' }]]);
  assert.equal(answer.kind === 'page' && answer.etag, '"h1"');
  assert.equal(answer.kind === 'page' && answer.page.size, 2);
});

test('History is the same while the server says 304, unavailable on 503, and refused when unreadable or unanswered', async () => {
  const ask = (get: Fetch, etag?: string) => loadHistory(parseQuery(''), etag as undefined, get);
  assert.deepEqual(await ask(answering(304, null), '"h0"'), { kind: 'same', build: null });
  assert.deepEqual(await ask(answering(503, { unavailable: 'missing' })), { kind: 'unavailable', why: 'missing', build: null });
  assert.deepEqual(await ask(answering(503, { unavailable: 'gone' })), { kind: 'refused', why: 'unreadable', build: null });
  const changed = golden();
  delete changed.rows[0].ended;
  assert.deepEqual(await ask(answering(200, changed)), { kind: 'refused', why: 'unreadable', build: null });
  assert.deepEqual(await ask(answering(200, { rows: 'x' })), { kind: 'refused', why: 'unreadable', build: null });
  assert.deepEqual(await ask(answering(500, {})), { kind: 'refused', why: 'failed', build: null });
  assert.deepEqual(
    await ask(async () => {
      throw new TypeError('Failed to fetch');
    }),
    { kind: 'refused', why: 'failed', build: null },
  );
});

test('the inlined History is read with its ETag, and none this build can read is none', () => {
  const read = readHistory(JSON.stringify(golden()), '"h1"');
  assert.equal(read?.kind === 'page' && read.etag, '"h1"');
  assert.equal(read?.kind === 'page' && read.page.rows.length, 3);
  assert.equal(readHistory(null, null), null);
  assert.equal(readHistory('{"rows":1}', null), null);
  assert.equal(readHistory('not json', null), null);
});
