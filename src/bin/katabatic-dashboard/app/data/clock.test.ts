import assert from 'node:assert/strict';
import { test } from 'node:test';
import { freezable, pageNow } from './clock.ts';

test('the page clock gives whole epoch seconds, part-way through a second', () => {
  assert.equal(pageNow(() => 1767405900318), 1767405900);
});

test('a clock runs until the page is updated, then keeps the moment it learned of it', () => {
  let time = 100;
  const clock = freezable(() => time);
  assert.equal(clock(false), 100);
  time = 105;
  assert.equal(clock(false), 105);
  time = 110;
  assert.equal(clock(true), 110);
  time = 200;
  assert.equal(clock(true), 110);
});
