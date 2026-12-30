import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { decodeEventsPage } from '../meaning/events.ts';
import { decodeLive, type Live } from '../meaning/live.ts';
import { parseQuery } from '../meaning/query.ts';
import type { FeedAnswer } from './feed.ts';
import type { Fetch } from './fetch.ts';
import { createPoller, type Snapshot } from './poller.ts';

const fixture = (name: string): any =>
  JSON.parse(readFileSync(new URL(`../../../../../tests/fixtures/dashboard-api/${name}.json`, import.meta.url), 'utf8'));

/** A server that names versions as the real one does: a matching If-None-Match gets a 304. */
function fakeServer() {
  const server = {
    // Bumping a version is how a test says "the list moved".
    liveVersion: 1,
    listVersion: 1,
    down: false,
    requests: [] as Array<{ url: string; ifNoneMatch: string | undefined }>,
    liveEtag: () => `"live-${server.liveVersion}-${server.listVersion}"`,
    listEtag: () => `"list-${server.listVersion}"`,
    get: (async (url, init) => {
      const ifNoneMatch = init?.headers['If-None-Match'];
      server.requests.push({ url, ifNoneMatch });
      if (server.down) throw new TypeError('Failed to fetch');
      const live = url === '/api/v0/live';
      const etag = live ? server.liveEtag() : server.listEtag();
      const body = live ? { ...fixture('live'), versions: { events: server.listEtag() } } : fixture('events');
      return ifNoneMatch === etag
        ? { status: 304, headers: { get: () => null }, json: async () => JSON.parse('') }
        : { status: 200, headers: { get: (name: string) => (name.toLowerCase() === 'etag' ? etag : null) }, json: async () => body };
    }) as Fetch,
  };
  return server;
}

function fakeTimers() {
  const timers = {
    pending: [] as Array<{ fn: () => void; ms: number }>,
    set: (fn: () => void, ms: number) => {
      const timer = { fn, ms };
      timers.pending.push(timer);
      return timer;
    },
    clear: (handle: unknown) => {
      timers.pending = timers.pending.filter((timer) => timer !== handle);
    },
    /** Runs the one timer that is waiting. */
    fire: () => {
      assert.equal(timers.pending.length, 1, 'exactly one timer is waiting');
      timers.pending.shift()!.fn();
    },
  };
  return timers;
}

function setup(
  options: { visible?: boolean; live?: Live | null; list?: FeedAnswer | null; through?: (get: Fetch) => Fetch } = {},
) {
  const server = fakeServer();
  const timers = fakeTimers();
  const view = { visible: options.visible ?? true };
  const poller = createPoller({
    query: parseQuery(''),
    get: options.through?.(server.get) ?? server.get,
    timer: timers,
    visible: () => view.visible,
    live: options.live ?? null,
    list: options.list ?? null,
  });
  const notified: Snapshot[] = [];
  poller.subscribe((snapshot) => notified.push(snapshot));
  return { server, timers, view, poller, notified };
}

const urls = (server: ReturnType<typeof fakeServer>): string[] => server.requests.map((request) => request.url);

test('a visible page asks for the Live view once a second, naming the version it holds', async () => {
  const { server, timers, poller } = setup();
  poller.start();
  assert.deepEqual(server.requests, []);
  assert.equal(timers.pending[0]?.ms, 1000);
  timers.fire();
  await poller.idle();
  assert.equal(server.requests[0]?.url, '/api/v0/live');
  assert.equal(server.requests[0]?.ifNoneMatch, undefined);
  assert.equal(timers.pending[0]?.ms, 1000);
  timers.fire();
  await poller.idle();
  assert.deepEqual(server.requests.filter((request) => request.url === '/api/v0/live').at(-1)?.ifNoneMatch, '"live-1-1"');
});

const seeded = (etag: string): FeedAnswer => ({ kind: 'page', page: decodeEventsPage(fixture('events')), etag });
const tick = async ({ timers, poller }: ReturnType<typeof setup>): Promise<void> => {
  timers.fire();
  await poller.idle();
};

test('the list is asked for only when the Live view says its version moved, naming the version held', async () => {
  const context = setup({ list: seeded('"list-1"'), live: decodeLive(fixture('live')) });
  context.poller.start();
  await tick(context);
  await tick(context);
  assert.deepEqual(urls(context.server), ['/api/v0/live', '/api/v0/live']);
  context.server.listVersion = 2;
  await tick(context);
  assert.deepEqual(context.server.requests.slice(2), [
    { url: '/api/v0/live', ifNoneMatch: '"live-1-1"' },
    { url: '/api/v0/events', ifNoneMatch: '"list-1"' },
  ]);
  assert.equal((context.poller.snapshot().list as { etag: string }).etag, '"list-2"');
  await tick(context);
  assert.deepEqual(urls(context.server).slice(4), ['/api/v0/live']);
});

test('a hidden page asks for nothing, and asks at once when shown', async () => {
  const context = setup();
  context.poller.start();
  await tick(context);
  assert.equal(context.server.requests.length > 0, true);
  const before = context.server.requests.length;

  context.view.visible = false;
  context.poller.visibilityChanged();
  assert.deepEqual(context.timers.pending, []);
  await context.poller.idle();
  assert.equal(context.server.requests.length, before);

  context.view.visible = true;
  context.poller.visibilityChanged();
  await context.poller.idle();
  assert.equal(context.server.requests.length, before + 1);
  assert.equal(context.timers.pending[0]?.ms, 1000);
});

test('a page that starts hidden asks for nothing until shown', async () => {
  const context = setup({ visible: false });
  context.poller.start();
  assert.deepEqual(context.timers.pending, []);
  context.view.visible = true;
  context.poller.visibilityChanged();
  await context.poller.idle();
  assert.equal(urls(context.server)[0], '/api/v0/live');
});

test('a request is never asked while another is out; the next wait starts when it settles', async () => {
  const release: Array<() => void> = [];
  let out = 0;
  let mostOut = 0;
  const context = setup({
    through: (inner) => async (url, init) => {
      out += 1;
      mostOut = Math.max(mostOut, out);
      await new Promise<void>((resolve) => release.push(resolve));
      out -= 1;
      return inner(url, init);
    },
  });
  const { poller } = context;
  poller.start();
  context.timers.fire();
  assert.deepEqual(context.timers.pending, [], 'no wait while the ask is out');
  poller.visibilityChanged();
  await Promise.resolve();
  assert.equal(release.length, 1);
  while (release.length > 0) {
    release.shift()!();
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
  await poller.idle();
  assert.equal(mostOut, 1);
  assert.equal(context.timers.pending.length, 1);
});

test('when the server cannot be reached the last view stays, marked not current, until it answers again', async () => {
  const context = setup({ list: seeded('"list-1"') });
  context.poller.start();
  await tick(context);
  const known = context.poller.snapshot();
  assert.equal(known.current, true);
  assert.ok(known.live !== null);

  context.server.down = true;
  await tick(context);
  await tick(context);
  const stale = context.poller.snapshot();
  assert.equal(stale.current, false);
  assert.equal(stale.live, known.live);
  assert.equal(stale.list, known.list);
  assert.equal(context.timers.pending.length, 1, 'it keeps trying');

  context.server.down = false;
  await tick(context);
  assert.equal(context.poller.snapshot().current, true);
});

test('a subscriber is told of changes only: not of a 304, nor of a failure it was already told of', async () => {
  const context = setup({ list: seeded('"list-1"') });
  context.poller.start();
  await tick(context);
  const told = (): number => context.notified.length;
  const first = told();
  assert.equal(first, 1, 'the first full answer replaces the inlined view');

  await tick(context);
  await tick(context);
  assert.equal(told(), first, 'a 304 is not news');

  context.server.down = true;
  await tick(context);
  assert.equal(told(), first + 1);
  assert.equal(context.notified.at(-1)?.current, false);
  await tick(context);
  assert.equal(told(), first + 1);

  context.server.down = false;
  await tick(context);
  assert.equal(told(), first + 2);
  assert.equal(context.notified.at(-1)?.current, true);

  context.server.listVersion = 2;
  await tick(context);
  assert.equal(told(), first + 3, 'a list that moved is told once, with the Live view that named it');
});

test('the first ask for the list is made when none was seeded, and a failed first answer is retried', async () => {
  const context = setup({ list: { kind: 'refused', why: 'failed' } });
  context.poller.start();
  assert.equal(context.poller.snapshot().current, false);
  await tick(context);
  assert.deepEqual(urls(context.server), ['/api/v0/live', '/api/v0/events']);
  assert.equal(context.poller.snapshot().list?.kind, 'page');
  assert.equal(context.poller.snapshot().current, true);
});

test('a pushed version asks for the list the same way a polled one does, and one already held asks for nothing', async () => {
  const context = setup({ list: seeded('"list-1"') });
  context.poller.versionMoved('"list-1"');
  await context.poller.idle();
  assert.deepEqual(context.server.requests, []);
  context.server.listVersion = 2;
  context.poller.versionMoved('"list-2"');
  await context.poller.idle();
  assert.deepEqual(context.server.requests, [{ url: '/api/v0/events', ifNoneMatch: '"list-1"' }]);
  assert.equal(context.notified.length, 1);
});

test('the first answer for the list, arriving after the poller started, is kept unless the poller already has one', async () => {
  const late = setup();
  late.poller.start();
  late.poller.seedList(seeded('"list-1"'));
  assert.equal(late.notified.length, 1);
  assert.equal(late.poller.snapshot().list?.kind, 'page');

  const early = setup();
  early.poller.start();
  await tick(early);
  const held = early.poller.snapshot().list;
  early.poller.seedList({ kind: 'refused', why: 'failed' });
  assert.equal(early.poller.snapshot().list, held);
});

test('a list answered 304 for the version Live names is not asked for again until Live names another', async () => {
  const asked: Array<string | undefined> = [];
  const notModified = (get: Fetch): Fetch =>
    (async (url, init) => {
      if (url !== '/api/v0/events') return get(url, init);
      asked.push(init?.headers['If-None-Match']);
      return { status: 304, headers: { get: () => null }, json: async () => JSON.parse('') };
    }) as Fetch;
  const context = setup({ list: seeded('"list-1"'), through: notModified });
  context.server.listVersion = 2;
  context.poller.start();
  await tick(context);
  assert.deepEqual(asked, ['"list-1"']);
  await tick(context);
  await tick(context);
  assert.deepEqual(asked, ['"list-1"'], 'the version Live names has been answered for');
  context.server.listVersion = 3;
  await tick(context);
  assert.deepEqual(asked, ['"list-1"', '"list-1"'], 'a different version is asked for, still against the list on show');
});
