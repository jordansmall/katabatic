import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { readLive } from './live.ts';

const golden = readFileSync(new URL('../../../../../tests/fixtures/dashboard-api/live.json', import.meta.url), 'utf8');

test('the inlined Live view is the decoded resource', () => {
  assert.equal(readLive(golden)?.pool?.size, 3);
  // The server writes `<` as an escape so the JSON cannot end its script element.
  assert.deepEqual(readLive(golden.replaceAll('"quiet"', '"\\u003c/script>"'))?.projects[0]?.name, '</script>');
});

test('an inlined view that is missing, not JSON or of another shape is none', () => {
  assert.equal(readLive(null), null);
  assert.equal(readLive('<html>'), null);
  assert.equal(readLive('{"status":{}}'), null);
});
