import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createLogFollower, following, type LogFetch } from './log.ts';

const bytes = (text: string): Uint8Array => new TextEncoder().encode(text);

type Reply = { status: number; range?: string; body?: Uint8Array | string };

/** A log server that answers each ask in turn from `replies`, noting the address and headers asked with. */
function serving(replies: Array<Reply | Error>): { get: LogFetch; asked: Array<[string, Record<string, string>]> } {
  const asked: Array<[string, Record<string, string>]> = [];
  const get: LogFetch = async (url, headers) => {
    asked.push([url, headers]);
    const next = replies.shift();
    if (next === undefined || next instanceof Error) throw next ?? new Error('unexpected ask');
    const body = typeof next.body === 'string' ? bytes(next.body) : (next.body ?? new Uint8Array());
    return {
      status: next.status,
      headers: { get: (name: string) => (name.toLowerCase() === 'content-range' ? (next.range ?? null) : null) },
      arrayBuffer: async () => body.buffer.slice(body.byteOffset, body.byteOffset + body.byteLength) as ArrayBuffer,
      text: async () => new TextDecoder().decode(body),
    };
  };
  return { get, asked };
}

test('the first ask is for the last 64 KiB, and what comes replaces what is shown', async () => {
  const log = serving([{ status: 206, range: 'bytes 0-5/6', body: 'one\ntw' }]);
  const follower = createLogFollower('/log/a', 'raw', log.get);
  assert.deepEqual(await follower.step(), { kind: 'replace', content: 'one\ntw' });
  assert.deepEqual(log.asked, [['/log/a', { Range: 'bytes=-65536' }]]);
});

test('a cut from the end drops to the next line, which a cut from the start does not', async () => {
  const cut = serving([{ status: 206, range: 'bytes 4-14/15', body: 'ne\ntwo\nthree\n' }]);
  assert.deepEqual(await createLogFollower('/log/a', 'raw', cut.get).step(), { kind: 'replace', content: 'two\nthree\n' });
  const whole = serving([{ status: 206, range: 'bytes 0-3/4', body: 'one\n' }]);
  assert.deepEqual(await createLogFollower('/log/a', 'raw', whole.get).step(), { kind: 'replace', content: 'one\n' });
});

test('the next ask is for the bytes past what is shown, and what comes is appended', async () => {
  const log = serving([
    { status: 206, range: 'bytes 0-3/4', body: 'one\n' },
    { status: 206, range: 'bytes 4-7/8', body: 'two\n' },
  ]);
  const follower = createLogFollower('/log/a', 'raw', log.get);
  await follower.step();
  assert.deepEqual(await follower.step(), { kind: 'append', content: 'two\n' });
  assert.deepEqual(log.asked[1], ['/log/a', { Range: 'bytes=4-' }]);
});

test('a UTF-8 sequence split between two asks is whole when the second arrives', async () => {
  const snowman = bytes('☃\n'); // E2 98 83 0A
  const log = serving([
    { status: 206, range: 'bytes 0-1/5', body: snowman.slice(0, 2) },
    { status: 206, range: 'bytes 2-4/5', body: snowman.slice(2) },
  ]);
  const follower = createLogFollower('/log/a', 'raw', log.get);
  assert.deepEqual(await follower.step(), { kind: 'replace', content: '' });
  assert.deepEqual(await follower.step(), { kind: 'append', content: '☃\n' });
  assert.equal(log.asked[1]?.[1].Range, 'bytes=2-');
});

test('a 200 is the whole log again, and replaces what is shown', async () => {
  const log = serving([
    { status: 206, range: 'bytes 0-3/4', body: 'one\n' },
    { status: 200, body: 'fresh\n' },
    { status: 206, range: 'bytes 6-8/9', body: 'x\ny' },
  ]);
  const follower = createLogFollower('/log/a', 'raw', log.get);
  await follower.step();
  assert.deepEqual(await follower.step(), { kind: 'replace', content: 'fresh\n' });
  assert.deepEqual(await follower.step(), { kind: 'append', content: 'x\ny' });
  assert.equal(log.asked[2]?.[1].Range, 'bytes=6-');
});

test('a 416 at the length is no news, and the same ask is made again', async () => {
  const log = serving([
    { status: 206, range: 'bytes 0-3/4', body: 'one\n' },
    { status: 416, range: 'bytes */4' },
    { status: 206, range: 'bytes 4-7/8', body: 'two\n' },
  ]);
  const follower = createLogFollower('/log/a', 'raw', log.get);
  await follower.step();
  assert.equal(await follower.step(), null);
  assert.deepEqual(await follower.step(), { kind: 'append', content: 'two\n' });
  assert.equal(log.asked[2]?.[1].Range, 'bytes=4-');
});

test('a 416 beyond the length is a log that was replaced: the next ask starts again from its end', async () => {
  const log = serving([
    { status: 206, range: 'bytes 0-7/8', body: 'one\ntwo\n' },
    { status: 416, range: 'bytes */3' },
    { status: 206, range: 'bytes 0-2/3', body: 'ab\n' },
  ]);
  const follower = createLogFollower('/log/a', 'raw', log.get);
  await follower.step();
  assert.equal(await follower.step(), null);
  assert.deepEqual(await follower.step(), { kind: 'replace', content: 'ab\n' });
  assert.equal(log.asked[2]?.[1].Range, 'bytes=-65536');
});

test('a readable log is asked for as rows, and the next ask starts just past the last whole line', async () => {
  const log = serving([
    { status: 206, range: 'bytes 0-9/12', body: '<li>a</li>' },
    { status: 206, range: 'bytes 10-17/18', body: '<li>b</li>' },
  ]);
  const follower = createLogFollower('/log/a', 'readable', log.get);
  assert.deepEqual(await follower.step(), { kind: 'replace', content: '<li>a</li>' });
  assert.deepEqual(log.asked[0], ['/log/a', { Range: 'bytes=-65536', 'Log-View': 'readable' }]);
  assert.deepEqual(await follower.step(), { kind: 'append', content: '<li>b</li>' });
  assert.deepEqual(log.asked[1], ['/log/a', { Range: 'bytes=10-', 'Log-View': 'readable' }]);
});

test('an answer that arrives after the follower is stopped is ignored', async () => {
  let answer!: (response: Awaited<ReturnType<LogFetch>>) => void;
  const get: LogFetch = () => new Promise((resolve) => (answer = resolve));
  const follower = createLogFollower('/log/a', 'raw', get);
  const pending = follower.step();
  follower.stop();
  answer({ status: 206, headers: { get: () => 'bytes 0-3/4' }, arrayBuffer: async () => bytes('one\n').buffer as ArrayBuffer, text: async () => 'one\n' });
  assert.equal(await pending, null);
});

test('a second ask while one is in flight is not made', async () => {
  let release!: () => void;
  const gate = new Promise<void>((resolve) => (release = resolve));
  const log = serving([{ status: 206, range: 'bytes 0-3/4', body: 'one\n' }]);
  const follower = createLogFollower('/log/a', 'raw', async (url, headers) => (await gate, log.get(url, headers)));
  const first = follower.step();
  assert.equal(await follower.step(), null);
  release();
  assert.deepEqual(await first, { kind: 'replace', content: 'one\n' });
  assert.equal(log.asked.length, 1);
});

test('a failed ask shows nothing new, and the next ask goes on from the same place', async () => {
  const log = serving([
    { status: 206, range: 'bytes 0-3/4', body: 'one\n' },
    new Error('network'),
    { status: 500 },
    { status: 206, range: 'bytes 4-7/8', body: 'two\n' },
  ]);
  const follower = createLogFollower('/log/a', 'raw', log.get);
  await follower.step();
  assert.equal(await follower.step(), null);
  assert.equal(await follower.step(), null);
  assert.deepEqual(await follower.step(), { kind: 'append', content: 'two\n' });
  assert.deepEqual(log.asked.map(([, headers]) => headers.Range), ['bytes=-65536', 'bytes=4-', 'bytes=4-', 'bytes=4-']);
});

test('a log that is not there to read is said so once, and followed again if it comes back', async () => {
  const log = serving([
    { status: 404 },
    { status: 404 },
    { status: 206, range: 'bytes 0-3/4', body: 'one\n' },
  ]);
  const follower = createLogFollower('/log/a', 'raw', log.get);
  assert.deepEqual(await follower.step(), { kind: 'unreadable' });
  assert.equal(await follower.step(), null);
  assert.deepEqual(await follower.step(), { kind: 'replace', content: 'one\n' });
});

test('an open log is followed while the page is visible, unless the first live setting in its address is off', () => {
  assert.equal(following('', true), true);
  assert.equal(following('?live=off', true), false);
  assert.equal(following('?look=x&live=off', true), false);
  assert.equal(following('?live=on&live=off', true), true);
  assert.equal(following('?live=offline', true), true);
  assert.equal(following('', false), false);
});
