import assert from 'node:assert/strict';
import { test } from 'node:test';
import { reloadedBefore, reloadNow, type Moment } from './reload.ts';

const calm: Moment = { trigger: 'idle', idleMs: 0, typing: false, menuOpen: false };

test('a click the app handled in place reloads, even with a menu open', () => {
  assert.equal(reloadNow({ ...calm, trigger: 'click', menuOpen: true }), true);
});

test('a tab that has just been hidden reloads, with no menu in the way', () => {
  assert.equal(reloadNow({ ...calm, trigger: 'hidden' }), true);
});

test('nothing reloads while text is being typed', () => {
  for (const trigger of ['click', 'hidden', 'idle'] as const) {
    assert.equal(reloadNow({ ...calm, trigger, idleMs: 60_000, typing: true }), false, trigger);
  }
});

test('an idle page reloads after five seconds, not before', () => {
  assert.equal(reloadNow({ ...calm, idleMs: 4_999 }), false);
  assert.equal(reloadNow({ ...calm, idleMs: 5_000 }), true);
});

test('an idle page does not reload with a menu open', () => {
  assert.equal(reloadNow({ ...calm, idleMs: 60_000, menuOpen: true }), false);
});

test('a page that already reloaded once on this build, and still cannot read the server, does not reload again', () => {
  assert.equal(reloadedBefore('build-a', 'build-a'), true);
  assert.equal(reloadedBefore('build-a', 'build-b'), false);
  assert.equal(reloadedBefore(null, 'build-a'), false);
  assert.equal(reloadedBefore('', null), true);
});

test('a tab that has just been hidden does not reload with a menu open', () => {
  assert.equal(reloadNow({ ...calm, trigger: 'hidden', idleMs: 60_000, menuOpen: true }), false);
});
