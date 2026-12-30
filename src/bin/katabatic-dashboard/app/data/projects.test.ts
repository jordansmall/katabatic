import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import type { Fetch } from './fetch.ts';
import { loadProjects, readProjects } from './projects.ts';

const golden = (): any =>
  JSON.parse(readFileSync(new URL('../../../../../tests/fixtures/dashboard-api/projects.json', import.meta.url), 'utf8'));

const answering = (status: number, body: unknown, etag: string | null = null): Fetch => async () => ({
  status,
  headers: { get: (name: string) => (name.toLowerCase() === 'etag' ? etag : null) },
  json: async () => body,
});

test('the Projects page asks for the facts Live leaves out, naming the version it holds', async () => {
  const asked: Array<[string, unknown]> = [];
  const get: Fetch = async (url, init) => {
    asked.push([url, init?.headers]);
    return { status: 200, headers: { get: () => '"p1"' }, json: async () => golden() };
  };
  const answer = await loadProjects('"p0"', get);
  assert.deepEqual(asked, [['/api/v0/projects', { 'If-None-Match': '"p0"' }]]);
  assert.equal(answer.kind === 'page' && answer.etag, '"p1"');
  assert.equal(answer.kind === 'page' && answer.more.projects[0]?.name, 'quiet');
});

test('the facts are the same while the server says 304, and refused when unreadable or unanswered', async () => {
  assert.deepEqual(await loadProjects('"p0"', answering(304, null)), { kind: 'same', build: null });
  assert.deepEqual(await loadProjects(undefined, answering(200, { projects: 'x' })), { kind: 'refused', why: 'unreadable', build: null });
  assert.deepEqual(await loadProjects(undefined, answering(500, null)), { kind: 'refused', why: 'failed', build: null });
  assert.deepEqual(
    await loadProjects(undefined, async () => {
      throw new TypeError('Failed to fetch');
    }),
    { kind: 'refused', why: 'failed', build: null },
  );
});

test('the inlined facts are read with their ETag, and none this build can read is none', () => {
  const read = readProjects(JSON.stringify(golden()), '"p1"');
  assert.equal(read?.kind === 'page' && read.etag, '"p1"');
  assert.equal(readProjects(null, null), null);
  assert.equal(readProjects('{"projects":1}', null), null);
  assert.equal(readProjects('not json', null), null);
});
