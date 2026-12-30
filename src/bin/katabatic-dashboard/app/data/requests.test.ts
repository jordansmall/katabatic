import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Fetch } from './fetch.ts';
import { createRequests } from './requests.ts';

type Reply = { status: number; body: unknown };

/** A server whose answers the test gives, in the order the calls come; a call is held until its answer is given. */
function server() {
  const calls: { url: string; method: string | undefined; answer: (reply: Reply) => void }[] = [];
  const get: Fetch = (url, init) =>
    new Promise((resolve) => {
      calls.push({
        url,
        method: init?.method,
        answer: ({ status, body }) => resolve({ status, headers: { get: () => null }, json: async () => body }),
      });
    });
  return { get, calls };
}

/** A timer that runs what is due only when the test moves the clock. */
function clock() {
  let time = 0;
  const due: { at: number; fn: () => void; handle: number }[] = [];
  let next = 0;
  return {
    timer: {
      set(fn: () => void, ms: number) {
        due.push({ at: time + ms, fn, handle: ++next });
        return next;
      },
      clear(handle: unknown) {
        const at = due.findIndex((one) => one.handle === handle);
        if (at !== -1) due.splice(at, 1);
      },
    },
    now: () => time,
    async advance(ms: number) {
      time += ms;
      for (const one of due.splice(0).filter((one) => one.at <= time)) one.fn();
      await new Promise((resolve) => setTimeout(resolve, 0));
    },
  };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

function requests() {
  const remote = server();
  const time = clock();
  const changes: number[] = [];
  const asking = createRequests({ token: 'tok', timer: time.timer, now: time.now, get: remote.get, changed: () => changes.push(changes.length) });
  return { asking, remote, time, changes };
}

test('a click puts the Project at asked at once, before the POST is answered', () => {
  const { asking, remote, changes } = requests();
  void asking.ask('check-now', 'demo');
  assert.deepEqual(asking.stages().get('demo'), { kind: 'check-now', stage: { stage: 'asked' } });
  assert.equal(changes.length, 1);
  assert.deepEqual(remote.calls.map((call) => [call.url, call.method]), [['/api/v0/check-now', 'POST']]);
});

test('a POST that wrote nothing leaves the Project at failed, with why', async () => {
  const { asking, remote } = requests();
  const done = asking.ask('check-now', 'demo');
  remote.calls[0]?.answer({ status: 409, body: { error: 'not-running' } });
  await done;
  assert.deepEqual(asking.stages().get('demo'), {
    kind: 'check-now',
    stage: { stage: 'failed', failure: { failed: 'error', word: 'not-running' } },
  });
});

test('a 202 is written, and stays so until Katabatic answers; then it is taken up', async () => {
  const { asking, remote, time } = requests();
  const done = asking.ask('check-now', 'demo');
  remote.calls[0]?.answer({ status: 202, body: { id: 'r1', maxAge: 30 } });
  await done;
  assert.deepEqual(asking.stages().get('demo'), { kind: 'check-now', stage: { stage: 'written' } });
  await time.advance(1000);
  assert.equal(remote.calls[1]?.url, '/api/v0/requests/r1');
  remote.calls[1]?.answer({ status: 200, body: { answer: 'pending' } });
  await settle();
  assert.deepEqual(asking.stages().get('demo')?.stage, { stage: 'written' });
  await time.advance(1000);
  remote.calls[2]?.answer({ status: 200, body: { answer: 'accepted', at: 1, kind: 'check-now', target: 'demo' } });
  await settle();
  assert.deepEqual(asking.stages().get('demo')?.stage, { stage: 'taken-up' });
});

test('a Request Katabatic refuses is refused with its reason, and one left unanswered past maxAge is stale', async () => {
  const { asking, remote, time } = requests();
  const first = asking.ask('try-again', 'demo');
  remote.calls[0]?.answer({ status: 202, body: { id: 'r1', maxAge: 30 } });
  await first;
  await time.advance(1000);
  remote.calls[1]?.answer({ status: 200, body: { answer: 'refused', reason: 'not-backing-off', at: 1, kind: 'try-again', target: 'demo' } });
  await settle();
  assert.deepEqual(asking.stages().get('demo')?.stage, { stage: 'refused', reason: 'not-backing-off' });

  const second = asking.ask('check-now', 'demo');
  remote.calls[2]?.answer({ status: 202, body: { id: 'r2', maxAge: 2 } });
  await second;
  for (const call of [3, 4]) {
    await time.advance(1000);
    remote.calls[call]?.answer({ status: 200, body: { answer: 'pending' } });
    await settle();
  }
  assert.deepEqual(asking.stages().get('demo'), { kind: 'check-now', stage: { stage: 'stale' } });
});

test('a Project whose Request is still pending is not asked again, while a settled one can be', async () => {
  const { asking, remote } = requests();
  const first = asking.ask('check-now', 'demo');
  void asking.ask('check-now', 'demo');
  assert.equal(remote.calls.length, 1);
  remote.calls[0]?.answer({ status: 409, body: { error: 'not-running' } });
  await first;
  void asking.ask('check-now', 'demo');
  assert.equal(remote.calls.length, 2);
  assert.deepEqual(asking.stages().get('demo')?.stage, { stage: 'asked' });
});

test('leaving the page stops the following and forgets every mark, even one whose POST is still out', async () => {
  const { asking, remote, time, changes } = requests();
  const written = asking.ask('check-now', 'demo');
  remote.calls[0]?.answer({ status: 202, body: { id: 'r1', maxAge: 30 } });
  await written;
  const late = asking.ask('check-now', 'other');
  asking.leave();
  assert.equal(asking.stages().size, 0);
  const seen = changes.length;
  await time.advance(1000);
  assert.equal(remote.calls.length, 2, 'nothing is followed after leaving');
  remote.calls[1]?.answer({ status: 202, body: { id: 'r2', maxAge: 30 } });
  await late;
  await time.advance(1000);
  assert.equal(asking.stages().size, 0);
  assert.equal(remote.calls.length, 2);
  assert.equal(changes.length, seen);
});

test("an abort of a Child follows its own Request and never meets a Project's of the same name", async () => {
  const { asking, remote, time } = requests();
  const check = asking.ask('check-now', 'x');
  const abort = asking.ask('abort', 'x');
  assert.equal(remote.calls.length, 2, 'the pending check now does not hold the abort back');
  assert.deepEqual(asking.aborts().get('x'), { kind: 'abort', stage: { stage: 'asked' } });
  assert.deepEqual(asking.stages().get('x'), { kind: 'check-now', stage: { stage: 'asked' } });
  remote.calls[0]?.answer({ status: 409, body: { error: 'not-running' } });
  await check;
  remote.calls[1]?.answer({ status: 202, body: { id: 'a1', maxAge: 30 } });
  await abort;
  assert.deepEqual(asking.aborts().get('x'), { kind: 'abort', stage: { stage: 'written' } });
  assert.equal(asking.stages().get('x')?.kind, 'check-now');
  await time.advance(1000);
  assert.equal(remote.calls[2]?.url, '/api/v0/requests/a1');
  remote.calls[2]?.answer({ status: 200, body: { answer: 'accepted', at: 1, kind: 'abort', target: 'x' } });
  await settle();
  assert.deepEqual(asking.aborts().get('x')?.stage, { stage: 'taken-up' });
  assert.equal(asking.stages().get('x')?.stage.stage, 'failed');
  asking.leave();
  assert.equal(asking.aborts().size, 0);
});
