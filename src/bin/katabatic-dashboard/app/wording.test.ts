import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { compactDuration } from './wording.ts';

const cases: { seconds: number; compact: string }[] = JSON.parse(
  readFileSync(new URL('../../../../tests/fixtures/durations.json', import.meta.url), 'utf8'),
);

test('compactDuration reads as the shared table says', () => {
  for (const { seconds, compact } of cases) {
    assert.equal(compactDuration(seconds), compact, `${seconds}s`);
  }
});
