import assert from 'node:assert/strict';
import { test } from 'node:test';
import { appearance, rootAttributes } from './appearance.ts';

const none = { look: null, theme: null };

test('the asked look beats the stored one, which beats the configured default', () => {
  assert.equal(appearance('nord', { look: 'dracula', theme: null }, 'gruvbox').look, 'nord');
  assert.equal(appearance(null, { look: 'dracula', theme: null }, 'gruvbox').look, 'dracula');
  assert.equal(appearance(null, none, 'gruvbox').look, 'gruvbox');
});

test('a stored ledger is a choice of its own, over the configured default', () => {
  assert.equal(appearance(null, { look: 'ledger', theme: null }, 'nord').look, 'ledger');
});

test('an unknown or missing look falls through to the next source, and last to ledger', () => {
  assert.equal(appearance('plaid', { look: 'dracula', theme: null }, 'nord').look, 'dracula');
  assert.equal(appearance(null, { look: 'plaid', theme: null }, 'nord').look, 'nord');
  assert.equal(appearance(null, { look: 'plaid', theme: null }, 'plaid').look, 'ledger');
  assert.equal(appearance(null, none, undefined).look, 'ledger');
});

test('the theme is the stored light or dark, else auto, and never the query', () => {
  assert.equal(appearance(null, { look: null, theme: 'dark' }, undefined).theme, 'dark');
  assert.equal(appearance(null, { look: null, theme: 'light' }, undefined).theme, 'light');
  assert.equal(appearance(null, { look: null, theme: 'auto' }, undefined).theme, 'auto');
  assert.equal(appearance(null, { look: null, theme: 'sepia' }, undefined).theme, 'auto');
  assert.equal(appearance(null, none, undefined).theme, 'auto');
});

test('the root attributes mirror the server: no look for ledger, a pin only for light or dark', () => {
  assert.deepEqual(rootAttributes({ look: 'ledger', theme: 'auto' }), { look: null, theme: null, scheme: 'light dark' });
  assert.deepEqual(rootAttributes({ look: 'dracula', theme: 'light' }), { look: 'dracula', theme: 'light', scheme: 'light' });
  assert.deepEqual(rootAttributes({ look: 'ledger', theme: 'dark' }), { look: null, theme: 'dark', scheme: 'dark' });
});

test('a one-sided look writes no pin and takes its own side whatever the theme', () => {
  assert.deepEqual(rootAttributes({ look: 'nord', theme: 'light' }), { look: 'nord', theme: null, scheme: 'dark' });
  assert.deepEqual(rootAttributes({ look: 'nord-snow-storm', theme: 'dark' }), {
    look: 'nord-snow-storm',
    theme: null,
    scheme: 'light',
  });
});
