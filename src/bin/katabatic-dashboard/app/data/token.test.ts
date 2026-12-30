import assert from 'node:assert/strict';
import { test } from 'node:test';
import { readToken } from './token.ts';

const page = (meta: { content: string | null } | null) => ({
  querySelector: (selector: string) =>
    selector === 'meta[name="katabatic-token"]' && meta ? { getAttribute: (name: string) => (name === 'content' ? meta.content : null) } : null,
});

test('the token is the content of the page\'s katabatic-token meta element', () => {
  assert.equal(readToken(page({ content: 'abc123' })), 'abc123');
});

test('a page with no token, or an empty one, has actions off', () => {
  assert.equal(readToken(page(null)), null);
  assert.equal(readToken(page({ content: null })), null);
  assert.equal(readToken(page({ content: '' })), null);
});
