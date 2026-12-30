import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { loadChild, readChild } from './child.ts';
import type { Fetch } from './fetch.ts';

const golden = (): any =>
  JSON.parse(readFileSync(new URL('../../../../../tests/fixtures/dashboard-api/child.ended.json', import.meta.url), 'utf8'));

const answering = (status: number, body: unknown, etag: string | null = null): Fetch => async () => ({
  status,
  headers: { get: (name: string) => (name.toLowerCase() === 'etag' ? etag : null) },
  json: async () => body,
});

test('a Child page asks for the Child by its id, naming the version it holds', async () => {
  const asked: Array<[string, unknown]> = [];
  const get: Fetch = async (url, init) => {
    asked.push([url, init?.headers]);
    return { status: 200, headers: { get: () => '"c1"' }, json: async () => golden() };
  };
  const answer = await loadChild(golden().id, '"c0"', get);
  assert.deepEqual(asked, [[`/api/v0/children/${golden().id}`, { 'If-None-Match': '"c0"' }]]);
  assert.equal(answer.kind === 'page' && answer.etag, '"c1"');
  assert.equal(answer.kind === 'page' && answer.child.number, 1);
});

test('an id is asked for as one path segment', async () => {
  const asked: string[] = [];
  await loadChild('a/b?c', undefined, async (url) => {
    asked.push(url);
    return { status: 404, headers: { get: () => null }, json: async () => ({}) };
  });
  assert.deepEqual(asked, ['/api/v0/children/a%2Fb%3Fc']);
});

test('the Child is the same while the server says 304, not found on 404, and refused when unreadable or unanswered', async () => {
  assert.deepEqual(await loadChild('x', '"c0"', answering(304, null)), { kind: 'same', build: null });
  assert.deepEqual(await loadChild('x', undefined, answering(404, { error: 'not-found' })), { kind: 'refused', why: 'not-found', build: null });
  assert.deepEqual(await loadChild('x', undefined, answering(200, { id: 1 })), { kind: 'refused', why: 'unreadable', build: null });
  assert.deepEqual(await loadChild('x', undefined, answering(503, { unavailable: 'missing' })), { kind: 'refused', why: 'failed', build: null });
  assert.deepEqual(
    await loadChild('x', undefined, async () => {
      throw new TypeError('Failed to fetch');
    }),
    { kind: 'refused', why: 'failed', build: null },
  );
});

test('the inlined Child is read with its ETag, and none this build can read is none', () => {
  const read = readChild(JSON.stringify(golden()), '"c1"');
  assert.equal(read?.kind === 'page' && read.etag, '"c1"');
  assert.equal(read?.kind === 'page' && read.child.number, 1);
  assert.equal(readChild(null, null), null);
  assert.equal(readChild('{"id":1}', null), null);
  assert.equal(readChild('not json', null), null);
});
