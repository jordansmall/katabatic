import assert from 'node:assert/strict';
import { test } from 'node:test';
import { sameLastLines } from './fold.ts';

test('logs that end in the same three lines read the same as the peek, whatever came before and however they end', () => {
  assert.equal(sameLastLines('a\nb\nc\nd\ne\n', 'c\nd\ne'), true);
  assert.equal(sameLastLines('x\nb\nc\nd\ne  \n\n', 'y\nb\nc\nd\ne'), true);
});

test('logs whose last three lines differ from the peek do not', () => {
  assert.equal(sameLastLines('a\nb\nc\nd\ne\n', 'c\nd\nf'), false);
  assert.equal(sameLastLines('a\nb\nc\nd\ne\n', 'b\nc\nd'), false);
});

test('a log shorter than three lines reads the same only as the whole of the peek', () => {
  assert.equal(sameLastLines('one\n', 'one'), true);
  assert.equal(sameLastLines('one\n', 'zero\none'), false);
});
