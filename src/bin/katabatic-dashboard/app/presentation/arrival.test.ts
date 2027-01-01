import assert from 'node:assert/strict';
import { test } from 'node:test';
import { arrivals } from './arrival.ts';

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
