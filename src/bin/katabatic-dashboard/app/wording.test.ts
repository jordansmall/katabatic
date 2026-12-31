import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { ago, compactDuration } from './wording.ts';

// The table of duration cases the app's wording is checked against.
const cases: { seconds: number; compact: string; ago: string }[] = JSON.parse(
  readFileSync(new URL('../../../../tests/fixtures/durations.json', import.meta.url), 'utf8'),
);

test('compactDuration reads as the shared table says', () => {
  for (const { seconds, compact } of cases) {
    assert.equal(compactDuration(seconds), compact, `${seconds}s`);
  }
});

test('ago reads as the shared table says', () => {
  for (const { seconds, ago: text } of cases) {
    assert.equal(ago(seconds), text, `${seconds}s`);
  }
});
