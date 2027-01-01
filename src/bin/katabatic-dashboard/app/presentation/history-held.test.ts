import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { ChildRow, EventRow, HistoryDay } from '../meaning/history.ts';
import { arrivals, hold, type Held } from './arrival.ts';
import { heldItems, regroup, type HistoryItem } from './history-held.ts';

const child = (id: string | null, shown = false) => ({ type: 'child', id, work: { log: { text: 'Logs', href: '/', shown } } }) as unknown as ChildRow;
const event = (id: string) => ({ type: 'event', id }) as unknown as EventRow;
const day = (key: string, ...rows: (ChildRow | EventRow)[]): HistoryDay => ({ key, heading: `heading ${key}`, rows });

/** What a draw would show: each held item as its heading or its row's id, marked where it leaves. */
const shape = (held: Held<HistoryItem>[]) => held.map((h) => (h.card.kind === 'heading' ? h.card.day.heading : `${h.card.row.id}`) + (h.leaving ? ' leaving' : ''));
const groups = (held: Held<HistoryItem>[]) =>
  regroup(held).map((g) => ({ heading: g.heading === null ? null : shape([g.heading])[0], rows: shape(g.rows) }));

/** One refresh: hold against what was drawn before, as the Ledger does. */
const draw = (previous: Held<HistoryItem>[], days: HistoryDay[], logsOpen = false) => hold(previous, heldItems(days, logsOpen).cards, true);

test('the first row of a new day arrives with its heading', () => {
  const first = draw([], [day('d2', child('a'))]);
  const { cards, keys } = heldItems([day('d1', child('b')), day('d2', child('a'))], false);
  const fresh = arrivals(new Set(first.map((h) => h.key)), keys);
  assert.deepEqual(
    cards.filter((c) => fresh.has(c.key)).map((c) => (c.card.kind === 'heading' ? c.card.day.key : `${c.card.row.id}`)),
    ['d1', 'b'],
  );
});

test('a day whose rows were all dropped stays in place leaving, heading and rows, showing what it last showed', () => {
  const before = draw([], [day('d1', child('a'), event('b')), day('d2', child('c'))]);
  const after = draw(before, [day('d2', child('c'))]);
  assert.deepEqual(groups(after), [
    { heading: 'heading d1 leaving', rows: ['a leaving', 'b leaving'] },
    { heading: 'heading d2', rows: ['c'] },
  ]);
  assert.equal(after[0].card, before[0].card);
});

test('a row dropped from a day that remains leaves in its place under the live heading', () => {
  const before = draw([], [day('d1', child('a'), child('b'), child('c'))]);
  assert.deepEqual(groups(draw(before, [day('d1', child('a'), child('c'))])), [{ heading: 'heading d1', rows: ['a', 'b leaving', 'c'] }]);
});

test('a row that comes back while it leaves arrives fresh beside the leaving one', () => {
  const before = draw([], [day('d1', child('a'), child('b'))]);
  const leaving = draw(before, [day('d1', child('a'))]);
  const back = draw(leaving, [day('d1', child('a'), child('b'))]);
  assert.deepEqual(groups(back), [{ heading: 'heading d1', rows: ['a', 'b', 'b leaving'] }]);
  assert.equal(new Set(back.map((h) => h.id)).size, back.length);
});

test('a keyless row, and one with its logs open, go at once and never arrive', () => {
  const days = [day('d1', child(null), child('a', true), child('b'))];
  const { cards, keys } = heldItems(days, true);
  assert.deepEqual(keys, ['day:d1', JSON.stringify(['child', 'd1', 'b'])]);
  const before = hold([], cards, true);
  assert.deepEqual(groups(draw(before, [day('d1', child('b'))], true)), [{ heading: 'heading d1', rows: ['b'] }]);
  assert.deepEqual(groups(draw(before, [], true)), [{ heading: 'heading d1 leaving', rows: ['b leaving'] }]);
});

test('a row whose logs are shown but not open stays a row that fades', () => {
  assert.equal(heldItems([day('d1', child('a', true))], false).keys.length, 2);
});

test('a day of rows that all go at once takes its heading with them', () => {
  const before = draw([], [day('d1', child(null), child('a', true)), day('d2', child('b'))], true);
  assert.deepEqual(groups(draw(before, [day('d2', child('b'))], true)), [{ heading: 'heading d2', rows: ['b'] }]);
});

test('a keyless row that shares a place with a keyed one, and one in another day, never share a key', () => {
  const { cards } = heldItems([day('d1', child(null), child('0')), day('d1#2', child(null), event('0'))], false);
  assert.equal(new Set(cards.map((c) => c.key)).size, cards.length);
});

test('a row that moves to another day leaves the one and arrives in the other, each under its own heading', () => {
  const before = draw([], [day('d1', child('a'), child('x')), day('d2', child('b'))]);
  const after = draw(before, [day('d1', child('x')), day('d2', child('a'), child('b'))]);
  assert.deepEqual(groups(after), [
    { heading: 'heading d1', rows: ['a leaving', 'x'] },
    { heading: 'heading d2', rows: ['a', 'b'] },
  ]);
});

test('rows held before any heading still regroup', () => {
  const [h, a] = draw([], [day('d1', child('a'))]);
  const row = (id: string): Held<HistoryItem> => ({ ...a, card: { kind: 'row', row: child(id) } as HistoryItem });
  assert.deepEqual(groups([row('y'), row('z'), h]), [
    { heading: null, rows: ['y', 'z'] },
    { heading: 'heading d1', rows: [] },
  ]);
});
