import assert from 'node:assert/strict';
import { test } from 'node:test';
import { arrivals, hold, type Held } from './arrival.ts';

test('nothing arrives before a first draw has settled', () => {
  assert.deepEqual([...arrivals(null, ['a', 'b'])], []);
});

test('a key that was not drawn before arrives, and one that was does not', () => {
  assert.deepEqual([...arrivals(new Set(['a', 'c']), ['a', 'b', 'c'])], ['b']);
});

test('the same cards again arrive as nothing', () => {
  assert.deepEqual([...arrivals(new Set(['a', 'b']), ['b', 'a'])], []);
});

test('the first card after nothing was running arrives', () => {
  assert.deepEqual([...arrivals(new Set(), ['a'])], ['a']);
});

const live = (key: string, opened = false) => ({ key, card: `card ${key}`, opened });
const held = (entries: Held<string>[]) => entries.map((e) => `${e.id}${e.leaving ? ' leaving' : ''}`);

test('a card whose Child has finished stays where it was, leaving, with what it last showed', () => {
  const before = hold([], [live('a'), live('b'), live('c')], true);
  const after = hold(before, [live('a'), live('c')], true);
  assert.deepEqual(held(after), ['a', 'b~out1 leaving', 'c']);
  assert.equal(after[1].card, 'card b');
  assert.equal(after[1].key, 'b');
});

test('a card that was open when its Child finished is not kept, nor is any without motion', () => {
  const before = hold([], [live('a'), live('b', true)], true);
  assert.deepEqual(held(hold(before, [live('a')], true)), ['a']);
  assert.deepEqual(held(hold(hold([], [live('a'), live('b')], false), [live('a')], false)), ['a']);
});

test('a Child that comes back while its card leaves is a new card beside the leaving one', () => {
  const leaving = hold(hold([], [live('a'), live('b')], true), [live('a')], true);
  const back = hold(leaving, [live('a'), live('b')], true);
  assert.deepEqual(held(back), ['a', 'b', 'b~out1 leaving']);
  assert.deepEqual(held(hold(back, [live('a'), live('b')], true)), held(back));
  assert.deepEqual(held(hold(back, [live('a')], true)), ['a', 'b~out2 leaving', 'b~out1 leaving']);
});

test('the same cards again are the same held cards, and a leaving one is kept as it was', () => {
  const before = hold([], [live('a'), live('b')], true);
  const leaving = hold(before, [live('a')], true);
  assert.equal(hold(leaving, [live('a')], true)[1], leaving[1]);
  assert.equal(hold(before, [live('a'), live('b')], true).length, 2);
});
