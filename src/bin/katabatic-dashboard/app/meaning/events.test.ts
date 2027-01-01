import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { DecodeError } from './decode.ts';
import { decodeEventsPage } from './events.ts';

const golden = (): any =>
  JSON.parse(
    readFileSync(new URL('../../../../../tests/fixtures/dashboard-api/events.json', import.meta.url), 'utf8'),
  );

test('every entry of the golden events.json decodes, each as the kind it is', () => {
  const json = golden();
  const page = decodeEventsPage(json);
  assert.equal(page.events.length, json.events.length);
  assert.deepEqual(
    [...new Set(page.events.map((entry) => entry.kind))].sort(),
    [...new Set<string>(json.events.map((entry: any) => entry.kind))].sort(),
  );
  assert.equal(page.size, 100);
  assert.equal(page.older, null);
  assert.equal(page.readAny, true);
  assert.deepEqual(page.filter, { project: null, kind: null, routine: true });
  assert.equal(page.projects.length, 7);
});

const rejectedAt = (json: unknown, path: string): void =>
  assert.throws(
    () => decodeEventsPage(json),
    (error) => error instanceof DecodeError && error.path === path,
  );

// Edits a deep copy of the fixture, so each test breaks one thing in an otherwise good answer.
const edited = (change: (page: any) => void): unknown => {
  const page = golden();
  change(page);
  return page;
};

const entryOf = (page: any, kind: string, nth = 0): any => page.events.filter((e: any) => e.kind === kind)[nth];
const indexOf = (page: any, entry: any): number => page.events.indexOf(entry);

const rename = (object: any, from: string, to: string): void => {
  object[to] = object[from];
  delete object[from];
};

test('a renamed field is rejected, named by its path', () => {
  rejectedAt(edited((page) => rename(page, 'older', 'next')), '$.older');
  rejectedAt(edited((page) => rename(page.filter, 'routine', 'quiet')), '$.filter.routine');
  const started = (page: any) => indexOf(page, entryOf(page, 'child-started'));
  const at = started(golden());
  rejectedAt(
    edited((page) => rename(page.events[at], 'child', 'childNumber')),
    `$.events[${at}].child`,
  );
});

test('a deleted required field is rejected, an omitted optional one is not', () => {
  const page = golden();
  const ended = indexOf(page, entryOf(page, 'child-ended', 1));
  rejectedAt(edited((p) => delete p.readAny), '$.readAny');
  rejectedAt(edited((p) => delete p.events[ended].passLogs), `$.events[${ended}].passLogs`);
  rejectedAt(edited((p) => delete p.events[ended].id), `$.events[${ended}].id`);
  const held = indexOf(page, entryOf(page, 'held', 0));
  rejectedAt(edited((p) => delete p.events[held].cause), `$.events[${held}].cause`);
  const full = indexOf(page, entryOf(page, 'child-ended', 0));
  const bare = decodeEventsPage(
    edited((p) => {
      for (const name of ['issue', 'code', 'signal', 'reason', 'note', 'outcome', 'recover', 'pr', 'childId']) {
        delete p.events[full][name];
      }
    }),
  );
  assert.equal(bare.events[full]?.kind, 'child-ended');
});

test('a field a case does not have, or of the wrong type, is rejected', () => {
  const page = golden();
  const started = indexOf(page, entryOf(page, 'child-started'));
  rejectedAt(edited((p) => (p.events[started].extra = 1)), `$.events[${started}].extra`);
  rejectedAt(edited((p) => (p.events[started].slot = '1')), `$.events[${started}].slot`);
  rejectedAt(edited((p) => (p.events[started].childId = null)), `$.events[${started}].childId`);
  rejectedAt(edited((p) => (p.events[0].line = null)), '$.events[0].line');
});

test('a kind this build does not know is rejected unless the API wrapped it as unknown', () => {
  const page = golden();
  const started = indexOf(page, entryOf(page, 'child-started'));
  rejectedAt(edited((p) => (p.events[started].kind = 'sleeping-on-it')), `$.events[${started}].kind`);
  rejectedAt(edited((p) => delete p.events[started].kind), `$.events[${started}].kind`);
  rejectedAt(edited((p) => (p.events[started].kind = 7)), `$.events[${started}].kind`);
  rejectedAt(edited((p) => (p.events[0] = { id: 'x', kind: 'from-the-future', at: 1 })), '$.events[0].kind');
  const unknown = entryOf(page, 'unknown');
  assert.equal(unknown.event, 'sleeping-on-it');
  const decoded = decodeEventsPage(page).events.find((e) => e.kind === 'unknown');
  assert.deepEqual(decoded, unknown);
});

test('an unknown Hold cause decodes as a word or null, and a made-up cause is rejected', () => {
  const page = golden();
  const held = indexOf(page, entryOf(page, 'held', 0));
  assert.equal(page.events[held].cause, 'unknown');
  assert.equal(decodeEventsPage(edited((p) => (p.events[held].name = null))).events[held]?.kind, 'held');
  rejectedAt(edited((p) => (p.events[held].cause = 'new')), `$.events[${held}].cause`);
  rejectedAt(edited((p) => delete p.events[held].name), `$.events[${held}].name`);
});

test('the 503 answer is not taken for a page', () => {
  assert.throws(() => decodeEventsPage({ unavailable: 'missing' }), (e) => e instanceof DecodeError);
  assert.throws(() => decodeEventsPage({ error: 'not-found' }), (e) => e instanceof DecodeError);
  assert.throws(() => decodeEventsPage(null), (e) => e instanceof DecodeError);
});

test('the answer says which event the page runs through, and whether the cap stopped it', () => {
  const page = decodeEventsPage(golden());
  assert.deepEqual([page.through, page.capped, page.cap], [null, false, 1000]);
  const through = decodeEventsPage({ ...golden(), through: 'x', capped: true });
  assert.deepEqual([through.through, through.capped], ['x', true]);
  rejectedAt(edited((json) => rename(json, 'cap', 'limit')), '$.cap');
});
