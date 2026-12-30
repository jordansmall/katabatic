import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import type { Fetch } from './fetch.ts';
import type { RequestStage } from '../meaning/actions.ts';
import { askRequest, changePause, followRequest } from './actions.ts';

const fixture = (name: string): any =>
  JSON.parse(readFileSync(new URL(`../../../../../tests/fixtures/dashboard-api/${name}.json`, import.meta.url), 'utf8'));

type Sent = { url: string; method: string | undefined; headers: Record<string, string> | undefined; body: string | undefined };

/** A Fetch that records what it was sent and answers `status` with `body`; a `TypeError` is a dropped connection, a `SyntaxError` a body that is not JSON. */
function answering(status: number, body: unknown) {
  const sent: Sent[] = [];
  const get: Fetch = async (url, init) => {
    sent.push({ url, method: init?.method, headers: init?.headers, body: init?.body });
    if (body instanceof TypeError) throw body;
    return {
      status,
      headers: { get: () => null },
      json: async () => {
        if (body instanceof SyntaxError) throw body;
        return body;
      },
    };
  };
  return { get, sent };
}

test('a Request is asked with a POST naming the Project and carrying the token, and the 202 is written', async () => {
  const server = answering(202, fixture('accepted.check-now'));
  const result = await askRequest('check-now', 'demo', 'tok', server.get);
  assert.deepEqual(result, { written: { id: '01945f2c-0000-7000-8000-0000000000aa', maxAge: 30 } });
  assert.deepEqual(server.sent, [
    {
      url: '/api/v0/check-now',
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Katabatic-Token': 'tok' },
      body: '{"project":"demo"}',
    },
  ]);
});

test('no answer at all is a network failure, nothing written', async () => {
  const server = answering(0, new TypeError('Failed to fetch'));
  assert.deepEqual(await askRequest('try-again', 'demo', 'tok', server.get), { failed: { failed: 'network' } });
});

test('a refusing answer is the API\'s own word for why nothing was written', async () => {
  const stale = answering(403, fixture('actionError.stale-page'));
  assert.deepEqual(await askRequest('check-now', 'demo', 'tok', stale.get), { failed: { failed: 'error', word: 'stale-page' } });
  const notRunning = answering(409, fixture('actionError.not-running'));
  assert.deepEqual(await askRequest('check-now', 'demo', 'tok', notRunning.get), { failed: { failed: 'error', word: 'not-running' } });
});

test('a failing answer that is not the API\'s JSON is named by its status', async () => {
  const proxy = answering(502, new SyntaxError('Unexpected token < in JSON'));
  assert.deepEqual(await askRequest('check-now', 'demo', 'tok', proxy.get), { failed: { failed: 'error', word: 'http-502' } });
  const odd = answering(500, { oops: true });
  assert.deepEqual(await askRequest('check-now', 'demo', 'tok', odd.get), { failed: { failed: 'error', word: 'http-500' } });
});

test('a 202 whose body cannot be read leaves no id to follow, so it is a failure that says so', async () => {
  const odd = answering(202, { id: 7 });
  assert.deepEqual(await askRequest('check-now', 'demo', 'tok', odd.get), { failed: { failed: 'error', word: 'unreadable-answer' } });
  const html = answering(202, new SyntaxError('Unexpected token <'));
  assert.deepEqual(await askRequest('check-now', 'demo', 'tok', html.get), { failed: { failed: 'error', word: 'unreadable-answer' } });
});

test('a pause sends the trimmed length and resolves to the pause the Project now has', async () => {
  const server = answering(200, fixture('projectState.pause'));
  const result = await changePause('pause', 'demo', ' 2h ', 'tok', server.get);
  assert.deepEqual(result, {
    done: { project: 'demo', pause: { made: 1767225600, origin: { via: 'dashboard', user: null }, ends: 1767312001 } },
  });
  assert.deepEqual(server.sent, [
    {
      url: '/api/v0/pause',
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Katabatic-Token': 'tok' },
      body: '{"project":"demo","length":"2h"}',
    },
  ]);
});

test('a pause with no length, or only blanks, leaves the length out; a resume never sends one', async () => {
  for (const length of [null, '', '  ']) {
    const server = answering(200, fixture('projectState.pause'));
    await changePause('pause', 'demo', length, 'tok', server.get);
    assert.equal(server.sent[0]?.body, '{"project":"demo"}');
  }
  const server = answering(200, fixture('projectState.resume'));
  assert.deepEqual(await changePause('resume', 'demo', '2h', 'tok', server.get), { done: { project: 'demo', pause: null } });
  assert.equal(server.sent[0]?.url, '/api/v0/resume');
  assert.equal(server.sent[0]?.body, '{"project":"demo"}');
});

test('a pause the rules refuse names the rule; no answer is a network failure', async () => {
  const refused = answering(400, fixture('pauseRefused.undeclared'));
  assert.deepEqual(await changePause('pause', 'demo', '2h', 'tok', refused.get), { failed: { failed: 'refused', word: 'undeclared' } });
  const offline = answering(0, new TypeError('Failed to fetch'));
  assert.deepEqual(await changePause('resume', 'demo', null, 'tok', offline.get), { failed: { failed: 'network' } });
  const odd = answering(200, { project: 'demo', pause: null, at: 1 });
  assert.deepEqual(await changePause('resume', 'demo', null, 'tok', odd.get), { failed: { failed: 'error', word: 'unreadable-answer' } });
});

/** Timers that run only when a test fires them, and a clock a test moves. */
function fakeTime() {
  const time = {
    ms: 0,
    pending: [] as Array<{ fn: () => void; ms: number }>,
    timer: {
      set: (fn: () => void, ms: number) => {
        const timer = { fn, ms };
        time.pending.push(timer);
        return timer;
      },
      clear: (handle: unknown) => {
        time.pending = time.pending.filter((timer) => timer !== handle);
      },
    },
    now: () => time.ms,
    /** Lets a second pass, runs the one timer waiting, and lets its poll settle. */
    tick: async () => {
      assert.equal(time.pending.length, 1, 'exactly one timer is waiting');
      time.ms += time.pending[0]!.ms;
      time.pending.shift()!.fn();
      await new Promise((resolve) => setTimeout(resolve, 0));
    },
  };
  return time;
}

/** A Request's resource: answers in turn what `replies` holds, the last one for ever; a reply is a body, `304`, or an `Error` for no answer. */
function followed(replies: Array<{ answer: string; reason?: string } | 304 | 503 | Error>) {
  const asked: Array<{ url: string; ifNoneMatch: string | undefined }> = [];
  const get: Fetch = async (url, init) => {
    asked.push({ url, ifNoneMatch: init?.headers['If-None-Match'] });
    const reply = replies[Math.min(asked.length - 1, replies.length - 1)]!;
    if (reply instanceof Error) throw reply;
    const status = typeof reply === 'number' ? reply : 200;
    const etag = typeof reply === 'object' ? `"${JSON.stringify(reply)}"` : null;
    return { status, headers: { get: (name) => (name === 'ETag' ? etag : null) }, json: async () => reply };
  };
  return { get, asked };
}

test('a Request taken up is reported once, and then nothing more is asked', async () => {
  const time = fakeTime();
  const server = followed([fixture('requestAnswer.accepted')]);
  const stages: RequestStage[] = [];
  followRequest('r-1', 30, (stage) => stages.push(stage), { ...time, get: server.get });
  assert.deepEqual(server.asked, []);
  assert.equal(time.pending[0]?.ms, 1000);
  await time.tick();
  assert.deepEqual(server.asked, [{ url: '/api/v0/requests/r-1', ifNoneMatch: undefined }]);
  assert.deepEqual(stages, [{ stage: 'taken-up' }]);
  assert.deepEqual(time.pending, []);
});

test('a refusal is reported with its reason, and an id is asked for as one path segment', async () => {
  const time = fakeTime();
  const server = followed([fixture('requestAnswer.refused')]);
  const stages: RequestStage[] = [];
  followRequest('a/b c', 30, (stage) => stages.push(stage), { ...time, get: server.get });
  await time.tick();
  assert.equal(server.asked[0]?.url, '/api/v0/requests/a%2Fb%20c');
  assert.deepEqual(stages, [{ stage: 'refused', reason: 'no-such-child' }]);
  assert.deepEqual(time.pending, []);
});

test('a pending Request is asked again each second with the last ETag, through 304s and failures', async () => {
  const time = fakeTime();
  const pending = fixture('requestAnswer.pending');
  const server = followed([pending, 304, new TypeError('Failed to fetch'), 503, 304, fixture('requestAnswer.accepted')]);
  const stages: RequestStage[] = [];
  followRequest('r-1', 30, (stage) => stages.push(stage), { ...time, get: server.get });
  for (let round = 0; round < 5; round++) {
    await time.tick();
    assert.deepEqual(stages, [], 'nothing is reported while the answer is pending');
    assert.equal(time.pending[0]?.ms, 1000);
  }
  await time.tick();
  assert.deepEqual(
    server.asked.map((ask) => ask.ifNoneMatch),
    [undefined, `"${JSON.stringify(pending)}"`, `"${JSON.stringify(pending)}"`, `"${JSON.stringify(pending)}"`, `"${JSON.stringify(pending)}"`, `"${JSON.stringify(pending)}"`],
  );
  assert.deepEqual(stages, [{ stage: 'taken-up' }]);
});

test('a Request still pending maxAge seconds after it was written is stale, and is then left alone', async () => {
  const time = fakeTime();
  const server = followed([fixture('requestAnswer.pending')]);
  const stages: RequestStage[] = [];
  followRequest('r-1', 3, (stage) => stages.push(stage), { ...time, get: server.get });
  await time.tick();
  await time.tick();
  assert.deepEqual(stages, []);
  await time.tick();
  assert.deepEqual(stages, [{ stage: 'stale' }]);
  assert.equal(server.asked.length, 3);
  assert.deepEqual(time.pending, []);
});

test('an answer that comes at the poll the time runs out still wins; failed polls still run out the time', async () => {
  const time = fakeTime();
  const server = followed([fixture('requestAnswer.pending'), fixture('requestAnswer.accepted')]);
  const stages: RequestStage[] = [];
  followRequest('r-1', 2, (stage) => stages.push(stage), { ...time, get: server.get });
  await time.tick();
  await time.tick();
  assert.deepEqual(stages, [{ stage: 'taken-up' }]);

  const offline = followed([new TypeError('Failed to fetch')]);
  const other: RequestStage[] = [];
  const later = fakeTime();
  followRequest('r-2', 1, (stage) => other.push(stage), { ...later, get: offline.get });
  await later.tick();
  assert.deepEqual(other, [{ stage: 'stale' }]);
});

test('a stopped follower asks nothing more and reports nothing, even for an answer already on its way', async () => {
  const time = fakeTime();
  const server = followed([fixture('requestAnswer.pending')]);
  const stages: RequestStage[] = [];
  const stop = followRequest('r-1', 30, (stage) => stages.push(stage), { ...time, get: server.get });
  stop();
  assert.deepEqual(time.pending, []);

  let release: () => void = () => {};
  const slow: Fetch = async () => {
    await new Promise<void>((resolve) => (release = resolve));
    return { status: 200, headers: { get: () => null }, json: async () => fixture('requestAnswer.accepted') };
  };
  const inFlight = fakeTime();
  const stopSlow = followRequest('r-1', 30, (stage) => stages.push(stage), { ...inFlight, get: slow });
  await inFlight.tick();
  stopSlow();
  release();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual(stages, []);
  assert.deepEqual(inFlight.pending, []);
});

test('a Request whose poll never gets an answer still goes stale, and a late answer is not reported', async () => {
  const time = fakeTime();
  let release: () => void = () => {};
  const hung: Fetch = async () => {
    await new Promise<void>((resolve) => (release = resolve));
    return { status: 200, headers: { get: () => null }, json: async () => fixture('requestAnswer.accepted') };
  };
  const stages: RequestStage[] = [];
  followRequest('r-1', 2, (stage) => stages.push(stage), { ...time, get: hung });
  await time.tick();
  assert.deepEqual(stages, []);
  await time.tick();
  assert.deepEqual(stages, [{ stage: 'stale' }]);
  assert.deepEqual(time.pending, []);
  release();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual(stages, [{ stage: 'stale' }]);
});

test('an abort is asked with a POST naming the Child, not a Project, and the 202 is written', async () => {
  const server = answering(202, fixture('accepted.abort'));
  const result = await askRequest('abort', 'c1', 'tok', server.get);
  assert.deepEqual(result, { written: { id: '01945f2c-0000-7000-8000-0000000000aa', maxAge: 30 } });
  assert.deepEqual(server.sent, [
    {
      url: '/api/v0/abort',
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Katabatic-Token': 'tok' },
      body: '{"child":"c1"}',
    },
  ]);
});
