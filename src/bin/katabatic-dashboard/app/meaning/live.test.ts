import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { DecodeError } from './decode.ts';
import { decodeLive, decodeNotAvailable } from './live.ts';

const golden = (): unknown =>
  JSON.parse(
    readFileSync(new URL('../../../../../tests/fixtures/dashboard-api/live.json', import.meta.url), 'utf8'),
  );

test('the golden live.json decodes', () => {
  const live = decodeLive(golden());
  assert.equal(live.pool?.size, 3);
  assert.equal(live.children.length, 1);
  assert.equal(live.projects.length, 6);
});

test('the versions of the lists decode, the Events one with its quotes', () => {
  assert.equal(decodeLive(golden()).versions.events, '"0000000000000000"');
  assert.equal(decodeLive(golden()).versions.projects, '"0000000000000000"');
  assert.equal(decodeLive(golden()).versions.history, '"0000000000000000"');
});

const rejectedAt = (json: unknown, path: string): void =>
  assert.throws(
    () => decodeLive(json),
    (error) => error instanceof DecodeError && error.path === path,
  );

// Edits a deep copy of the fixture, so each test breaks one thing in an otherwise good answer.
const edited = (change: (live: any) => void): unknown => {
  const live = golden();
  change(live);
  return live;
};

const rename = (object: any, from: string, to: string): void => {
  object[to] = object[from];
  delete object[from];
};

test('a renamed field is rejected, named by its path', () => {
  rejectedAt(edited((live) => rename(live.pool, 'size', 'poolSize')), '$.pool.size');
  rejectedAt(
    edited((live) => rename(live.projects[2], 'probeFailed', 'probe_failed')),
    '$.projects[2].probeFailed',
  );
  rejectedAt(
    edited((live) => rename(live.projects[1].held[0].files[0], 'problem', 'issue')),
    '$.projects[1].held[0].files[0].problem',
  );
});

test('a deleted field is rejected', () => {
  // `usage` is one of two shapes, so the path is the answer's own, not a field of either.
  rejectedAt(edited((live) => delete live.usage.bucketSeconds), '$.usage');
  rejectedAt(edited((live) => delete live.children[0].waiting), '$.children[0].waiting');
  rejectedAt(edited((live) => delete live.children[0].peek), '$.children[0].peek');
  rejectedAt(edited((live) => delete live.projects[0].name), '$.projects[0].name');
});

test('an extra field, or a wrong type, is rejected', () => {
  rejectedAt(edited((live) => (live.pool.extra = 1)), '$.pool.extra');
  rejectedAt(edited((live) => (live.pool.size = '3')), '$.pool.size');
  rejectedAt(edited((live) => (live.actions = null)), '$.actions');
  rejectedAt(edited((live) => (live.projects[1].held[0].cause = 'new')), '$.projects[1].held[0].cause');
});

test('the 503 answer decodes, and only for a case it names', () => {
  assert.deepEqual(decodeNotAvailable({ unavailable: 'no-views' }), { unavailable: 'no-views' });
  assert.throws(() => decodeNotAvailable({ unavailable: 'on-fire' }), (e) => e instanceof DecodeError);
  assert.throws(() => decodeNotAvailable({ unavailable: 'missing', why: 'x' }), (e) => e instanceof DecodeError);
  assert.throws(() => decodeNotAvailable({ error: 'not-found' }), (e) => e instanceof DecodeError);
});

test('an unreadable status, an unavailable database and an unknown Hold decode', () => {
  const live = decodeLive({
    status: { unreadable: 'not-json' },
    actions: false,
    pool: null,
    children: [],
    events: { unavailable: 'unopenable' },
    usage: { unavailable: 'unopenable' },
    projects: [],
    versions: { events: '"0000000000000000"', projects: '"0000000000000000"', history: '"0000000000000000"' },
  });
  assert.deepEqual(live.status, { unreadable: 'not-json' });
  assert.deepEqual(live.usage, { unavailable: 'unopenable' });
  assert.equal(live.pool, null);

  const held = decodeLive(golden()).projects[5]?.held;
  assert.deepEqual(held, [
    { cause: 'unknown', name: 'from-the-future' },
    { cause: 'unknown', name: null },
  ]);
});

test('a status that was read carries nothing, and never both shapes', () => {
  rejectedAt(edited((live) => (live.status = { unreadable: 'missing', extra: 1 })), '$.status');
  rejectedAt(edited((live) => (live.status = { written: 1, age: 2 })), '$.status');
  assert.deepEqual(decodeLive(edited((live) => (live.status = {}))).status, {});
});
