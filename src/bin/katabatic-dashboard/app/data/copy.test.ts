import assert from 'node:assert/strict';
import { test } from 'node:test';
import { copyText } from './copy.ts';

test('the text is written to the clipboard, and the answer is whether it was', async () => {
  const written: string[] = [];
  const clipboard = { writeText: async (text: string) => void written.push(text) };
  assert.equal(await copyText(clipboard, 'pool.size = 2;'), true);
  assert.deepEqual(written, ['pool.size = 2;']);
});

test('no clipboard, as outside a secure origin, or one that refuses, is a copy that did not happen', async () => {
  assert.equal(await copyText(undefined, 'x'), false);
  assert.equal(await copyText({ writeText: () => Promise.reject(new Error('denied')) }, 'x'), false);
  assert.equal(await copyText({ writeText: () => { throw new Error('denied'); } }, 'x'), false);
});
