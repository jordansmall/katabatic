import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import type { Fetch } from './fetch.ts';
import { loadLive, readLive } from './live.ts';

const golden = readFileSync(new URL('../../../../../tests/fixtures/dashboard-api/live.json', import.meta.url), 'utf8');

test('the inlined Live view is the decoded resource', () => {
  assert.equal(readLive(golden)?.pool?.size, 3);
  // The server writes `<` as an escape so the JSON cannot end its script element.
  assert.deepEqual(readLive(golden.replaceAll('"quiet"', '"\\u003c/script>"'))?.projects[0]?.name, '</script>');
});

test('an inlined view that is missing, not JSON or of another shape is none', () => {
  assert.equal(readLive(null), null);
  assert.equal(readLive('<html>'), null);
  assert.equal(readLive('{"status":{}}'), null);
});

const liveAnswering = (status: number, body: unknown, etag: string | null = null): Fetch => async () => ({
  status,
  headers: { get: (name) => (name.toLowerCase() === 'etag' ? etag : null) },
  json: async () => body,
});

test('the Live view is asked for conditionally, and the answer carries its version', async () => {
  const asked: Array<[string, Record<string, string> | undefined]> = [];
  const get: Fetch = async (url, init) => {
    asked.push([url, init?.headers]);
    return liveAnswering(200, JSON.parse(golden), '"l2"')(url, init);
  };
  const answer = await loadLive('"l1"', get);
  assert.deepEqual(asked, [['/api/v0/live', { 'If-None-Match': '"l1"' }]]);
  assert.equal(answer.kind === 'live' && answer.live.pool?.size, 3);
  assert.equal(answer.kind === 'live' && answer.etag, '"l2"');
  await loadLive(undefined, get);
  assert.equal(asked[1]?.[1], undefined);
});

test('a 304 is the same Live view; no answer, another status or another shape is a failure', async () => {
  assert.deepEqual(await loadLive('"l1"', liveAnswering(304, null)), { kind: 'same' });
  assert.deepEqual(await loadLive(undefined, liveAnswering(304, null)), { kind: 'failed' });
  assert.deepEqual(await loadLive(undefined, liveAnswering(500, {})), { kind: 'failed' });
  assert.deepEqual(await loadLive(undefined, liveAnswering(200, { status: {} })), { kind: 'failed' });
  const offline: Fetch = async () => {
    throw new TypeError('Failed to fetch');
  };
  assert.deepEqual(await loadLive(undefined, offline), { kind: 'failed' });
});
