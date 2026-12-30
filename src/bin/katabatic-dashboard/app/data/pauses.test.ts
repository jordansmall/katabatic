import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { decodeLive, type Live, type LivePause } from '../meaning/live.ts';
import type { Fetch } from './fetch.ts';
import { COVER_MS, createPauses } from './pauses.ts';

type Reply = { status: number; body: unknown };

/** A server whose answers the test gives; a call is held until its answer is given. */
function server() {
  const calls: { url: string; body: string | undefined; answer: (reply: Reply) => void }[] = [];
  const get: Fetch = (url, init) =>
    new Promise((resolve) => {
      calls.push({
        url,
        body: init?.body,
        answer: ({ status, body }) => resolve({ status, headers: { get: () => null }, json: async () => body }),
      });
    });
  return { get, calls };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const PAUSED = { made: 100, origin: null, ends: 7300 };

function pauses() {
  const remote = server();
  const changes: number[] = [];
  const clock = { at: 1_000_000 };
  // The Live view the poller holds; a test sets it to say which poll the answer arrived after.
  const poller: { live: Live | null } = { live: null };
  const holding = createPauses({ token: 'tok', get: remote.get, now: () => clock.at, live: () => poller.live, changed: () => changes.push(changes.length) });
  return { holding, remote, changes, clock, poller };
}

test('a click is asked at once; the answer clears the typed length and leaves the stage done', async () => {
  const { holding, remote, changes } = pauses();
  holding.type('demo', ' 2h');
  assert.equal(holding.lengths().get('demo'), ' 2h');
  void holding.change('pause', 'demo');
  assert.deepEqual(holding.stages().get('demo'), { action: 'pause', stage: { stage: 'asked' } });
  assert.equal(remote.calls[0]?.body, '{"project":"demo","length":"2h"}');
  remote.calls[0]?.answer({ status: 200, body: { project: 'demo', pause: PAUSED } });
  await settle();
  assert.deepEqual(holding.stages().get('demo'), { action: 'pause', stage: { stage: 'done' } });
  assert.equal(holding.lengths().get('demo'), undefined);
  assert.ok(changes.length >= 3);
});

const live = decodeLive(JSON.parse(readFileSync(new URL('../../../../../tests/fixtures/dashboard-api/live.json', import.meta.url), 'utf8')));
const withPause = (pause: LivePause | null) => ({ ...live, status: { written: null, age: 0 }, projects: live.projects.map((p) => (p.name === 'quiet' ? { ...p, pause } : p)) });
const pauseOf = (shown: typeof live) => shown.projects.find((p) => p.name === 'quiet')?.pause;

/** Answers a pause (or, for none, a resume) of `quiet` while the poller holds `at`, as a click would. */
async function paused(answer: LivePause | null, at: Live | null = null, seen = pauses()) {
  seen.poller.live = at;
  void seen.holding.change(answer === null ? 'resume' : 'pause', 'quiet');
  seen.remote.calls[0]?.answer({ status: 200, body: { project: 'quiet', pause: answer } });
  await settle();
  return seen.holding;
}

test('the pause an answer gave shows on its card until a newer Live view agrees, so an older poll cannot flip it back', async () => {
  const stale = withPause(null);
  const holding = await paused(PAUSED, stale);
  // The view held when the answer arrived, drawn again, and the poll that was in flight then.
  assert.deepEqual(pauseOf(holding.apply(stale)), PAUSED);
  assert.deepEqual(pauseOf(holding.apply(stale)), PAUSED);
  assert.deepEqual(pauseOf(holding.apply(withPause(null))), PAUSED);
  const agreed = { ...PAUSED, origin: { via: 'dashboard', user: null } } as const;
  const holdingAgreed = await paused(PAUSED, stale);
  assert.deepEqual(pauseOf(holdingAgreed.apply(withPause(agreed))), agreed);
  // Agreed, so the override is spent: a later resume from elsewhere shows as it is.
  assert.equal(pauseOf(holdingAgreed.apply(withPause(null))), null);
});

test('a resume shows as not paused until a newer Live view agrees, and the second Live view after the answer wins', async () => {
  const pre = withPause(PAUSED);
  const resumed = await paused(null, pre);
  assert.equal(pauseOf(resumed.apply(pre)), null);
  assert.equal(pauseOf(resumed.apply(withPause(PAUSED))), null);
  assert.equal(pauseOf(resumed.apply(withPause(null))), null);
  assert.deepEqual(pauseOf(resumed.apply(withPause(PAUSED))), PAUSED);

  const elsewhere = await paused(PAUSED, withPause(null));
  const other = { made: 5, origin: null, ends: 9999 };
  assert.deepEqual(pauseOf(elsewhere.apply(withPause(null))), PAUSED);
  assert.deepEqual(pauseOf(elsewhere.apply(withPause(other))), other);
  assert.equal(pauseOf(elsewhere.apply(withPause(null))), null);
});

test('a resume right after a pause is not dropped by the poll from before the pause, nor by the one in flight', async () => {
  const { holding, remote, poller } = pauses();
  const before = withPause(null);
  poller.live = before;
  void holding.change('pause', 'quiet');
  remote.calls[0]?.answer({ status: 200, body: { project: 'quiet', pause: PAUSED } });
  await settle();
  void holding.change('resume', 'quiet');
  remote.calls[1]?.answer({ status: 200, body: { project: 'quiet', pause: null } });
  await settle();
  assert.equal(pauseOf(holding.apply(before)), null);
  // The poll that was running when the resume answered still read the pause from before it.
  assert.equal(pauseOf(holding.apply(withPause(PAUSED))), null);
  assert.equal(pauseOf(holding.apply(withPause(null))), null);
  assert.deepEqual(pauseOf(holding.apply(withPause(PAUSED))), PAUSED);
});

const writtenAt = (shown: typeof live, written: number | null) => ({ ...shown, status: { written, age: 0 } });

test('drawing the same not yet updated Live view again, as the clock ticks, keeps the cover', async () => {
  const stale = writtenAt(withPause(null), 500);
  const holding = await paused(PAUSED, stale);
  for (let draws = 0; draws < 5; draws += 1) assert.deepEqual(pauseOf(holding.apply(stale)), PAUSED);
});

test('an answer the Live view never agrees with stops covering it after COVER_MS', async () => {
  const stale = withPause(null);
  const seen = pauses();
  const holding = await paused(PAUSED, stale, seen);
  seen.clock.at += COVER_MS - 1;
  assert.deepEqual(pauseOf(holding.apply(stale)), PAUSED);
  seen.clock.at += 1;
  assert.equal(pauseOf(holding.apply(stale)), null);
});

test('a Project that is not on the Live view, and a Live view of no pause overrides, pass through unchanged', async () => {
  const { holding } = pauses();
  const shown = withPause(null);
  assert.equal(holding.apply(shown), shown);
});

test('a refused length is a failed stage that keeps what was typed, and a second click is ignored while one is out', async () => {
  const { holding, remote } = pauses();
  holding.type('demo', 'soon');
  void holding.change('pause', 'demo');
  void holding.change('pause', 'demo');
  assert.equal(remote.calls.length, 1);
  remote.calls[0]?.answer({ status: 400, body: { error: 'refused', refused: 'not-a-length' } });
  await settle();
  assert.deepEqual(holding.stages().get('demo'), {
    action: 'pause',
    stage: { stage: 'failed', failure: { failed: 'refused', word: 'not-a-length' } },
  });
  assert.equal(holding.lengths().get('demo'), 'soon');
  assert.equal(holding.apply(withPause(null)).projects.length, live.projects.length);
});

test('leaving the page forgets the marks and keeps what was typed', () => {
  const { holding } = pauses();
  holding.type('demo', '2h');
  void holding.change('pause', 'demo');
  holding.leave();
  assert.equal(holding.stages().size, 0);
  assert.equal(holding.lengths().get('demo'), '2h');
});

test('an answer that comes after the page was left sets no mark, but its pause still covers and its length is spent', async () => {
  const { holding, remote } = pauses();
  holding.type('quiet', '2h');
  void holding.change('pause', 'quiet');
  holding.leave();
  remote.calls[0]?.answer({ status: 200, body: { project: 'quiet', pause: PAUSED } });
  await settle();
  assert.equal(holding.stages().size, 0);
  assert.equal(holding.lengths().get('quiet'), undefined);
  assert.deepEqual(pauseOf(holding.apply(withPause(null))), PAUSED);

  void holding.change('pause', 'demo');
  holding.leave();
  remote.calls[1]?.answer({ status: 400, body: { error: 'refused', refused: 'not-a-length' } });
  await settle();
  assert.equal(holding.stages().size, 0);
});
