import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { ago, compactDuration } from './wording.ts';

// The table the Rust tests in wording.rs read too.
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
