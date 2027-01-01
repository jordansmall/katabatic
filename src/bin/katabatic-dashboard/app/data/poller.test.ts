import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { decodeEventsPage } from '../meaning/events.ts';
import { decodeLive, type Live } from '../meaning/live.ts';
import { parseQuery, type PageQuery } from '../meaning/query.ts';
import type { FeedAnswer } from './feed.ts';
import { decodeProjects } from '../meaning/projects.ts';
import { decodeChild } from '../meaning/child.ts';
import type { ProjectsAnswer } from './projects.ts';
import type { ChildAnswer } from './child.ts';
import { decodeHistory } from '../meaning/history.ts';
import type { HistoryAnswer } from './history.ts';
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
    projectsVersion: 1,
    childVersion: 1,
    historyVersion: 1,
    down: false,
    build: 'build-1' as string | null,
    /** Replaces the body of a 200 from the Live view or the list: how a test says "this build answers in another shape". */
    bodies: {} as Record<string, unknown>,
    requests: [] as Array<{ url: string; ifNoneMatch: string | undefined }>,
    // History's version joins the tag only once it has moved, so the tags of the other tests stay as they read.
    liveEtag: () => `"live-${server.liveVersion}-${server.listVersion}${server.historyVersion === 1 ? '' : `-h${server.historyVersion}`}"`,
    listEtag: () => `"list-${server.listVersion}"`,
    projectsEtag: () => `"projects-${server.projectsVersion}"`,
    childEtag: () => `"child-${server.childVersion}"`,
    historyEtag: () => `"history-${server.historyVersion}"`,
    get: (async (url, init) => {
      const ifNoneMatch = init?.headers['If-None-Match'];
      server.requests.push({ url, ifNoneMatch });
      if (server.down) throw new TypeError('Failed to fetch');
      const live = url === '/api/v0/live';
      const child = url.startsWith('/api/v0/children/');
      const history = url.startsWith('/api/v0/history');
      const etag = live ? server.liveEtag() : url === '/api/v0/projects' ? server.projectsEtag() : child ? server.childEtag() : history ? server.historyEtag() : server.listEtag();
      const body =
        server.bodies[url] ??
        (live
          ? { ...fixture('live'), versions: { events: server.listEtag(), projects: server.projectsEtag(), history: server.historyEtag() } }
          : url === '/api/v0/projects'
            ? fixture('projects')
            : child
              ? fixture('child.running')
              : history
                ? fixture('history')
                : fixture('events'));
      const header = (name: string): string | null => (name.toLowerCase() === 'x-katabatic-build' ? server.build : null);
      return ifNoneMatch === etag
        ? { status: 304, headers: { get: header }, json: async () => JSON.parse('') }
        : { status: 200, headers: { get: (name: string) => (name.toLowerCase() === 'etag' ? etag : header(name)) }, json: async () => body };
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
  options: {
    visible?: boolean;
    live?: Live | null;
    list?: FeedAnswer | null;
    projects?: ProjectsAnswer | null;
    wantsProjects?: boolean;
    child?: ChildAnswer | null;
    wantsChild?: string;
    history?: HistoryAnswer | null;
    wantsHistory?: boolean;
    build?: string | null;
    wantsList?: boolean;
    through?: (get: Fetch) => Fetch;
    answered?: () => void;
    deepened?: (next: PageQuery) => void;
    loadedOlder?: (said: string) => void;
    query?: string;
  } = {},
) {
  const server = fakeServer();
  const timers = fakeTimers();
  const view = { visible: options.visible ?? true };
  const clock = { now: 0 };
  const poller = createPoller({
    now: () => clock.now,
    query: parseQuery(options.query ?? ''),
    get: options.through?.(server.get) ?? server.get,
    timer: timers,
    visible: () => view.visible,
    live: options.live ?? null,
    list: options.list ?? null,
    projects: options.projects ?? null,
    wantsProjects: options.wantsProjects,
    child: options.child ?? null,
    wantsChild: options.wantsChild,
    history: options.history ?? null,
    wantsHistory: options.wantsHistory,
    build: 'build' in options ? options.build! : server.build,
    answered: options.answered,
    wantsList: options.wantsList,
    deepened: options.deepened,
    loadedOlder: options.loadedOlder,
  });
  const notified: Snapshot[] = [];
  poller.subscribe((snapshot) => notified.push(snapshot));
  return { server, timers, view, clock, poller, notified };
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

test('an answer from another build freezes the figures, ends the asking, and is told once', async () => {
  const known = decodeLive(fixture('live'));
  const context = setup({ list: seeded('"list-1"'), live: known });
  context.poller.start();
  await tick(context);
  const trusted = context.poller.snapshot();
  assert.equal(trusted.updated, false);
  const before = context.server.requests.length;
  const told = context.notified.length;

  context.server.build = 'build-2';
  context.server.liveVersion = 2;
  context.server.listVersion = 2;
  await tick(context);
  const after = context.poller.snapshot();
  assert.equal(after.updated, true);
  assert.equal(after.live, trusted.live, 'the answer that named the new build is not put on show');
  assert.equal(after.list, trusted.list);
  assert.deepEqual(urls(context.server).slice(before), ['/api/v0/live'], 'the list is not asked for either');
  assert.deepEqual(context.timers.pending, [], 'nothing more is scheduled');
  assert.equal(context.notified.length, told + 1);
  assert.equal(context.notified.at(-1)?.updated, true);

  context.poller.visibilityChanged();
  context.poller.versionMoved('"list-3"');
  context.poller.seedList(seeded('"list-3"'));
  await context.poller.idle();
  assert.equal(context.server.requests.length, before + 1);
  assert.deepEqual(context.timers.pending, []);
  assert.equal(context.notified.length, told + 1);
});

test('an answer that names no build, or a page that knows none, is not a different build', async () => {
  const unnamed = setup({ list: seeded('"list-1"') });
  unnamed.server.build = null;
  unnamed.poller.start();
  await tick(unnamed);
  assert.equal(unnamed.poller.snapshot().updated, false);

  const unknown = setup({ list: seeded('"list-1"'), build: null });
  unknown.poller.start();
  await tick(unknown);
  assert.equal(unknown.poller.snapshot().updated, false);
  assert.equal(unknown.timers.pending.length, 1);
});

test('a Live view this build cannot read is a reason to check the build, not a broken page', async () => {
  const context = setup({ list: seeded('"list-1"') });
  context.poller.start();
  await tick(context);
  const trusted = context.poller.snapshot();
  context.server.bodies['/api/v0/live'] = { status: {} };
  context.server.liveVersion = 2;
  await tick(context);
  const after = context.poller.snapshot();
  assert.equal(after.updated, true);
  assert.equal(after.live, trusted.live);
  assert.equal(after.current, true);
  assert.deepEqual(context.timers.pending, []);
});

test('a list this build cannot read, or that another build answers, freezes the page the same way', async () => {
  const unreadable = setup({ list: seeded('"list-1"') });
  unreadable.poller.start();
  await tick(unreadable);
  const trusted = unreadable.poller.snapshot();
  unreadable.server.bodies['/api/v0/events'] = { events: 'x' };
  unreadable.server.listVersion = 2;
  await tick(unreadable);
  assert.equal(unreadable.poller.snapshot().updated, true);
  assert.equal(unreadable.poller.snapshot().list, trusted.list, 'the refusal is not drawn over the list');
  assert.deepEqual(unreadable.timers.pending, []);

  // The build is named on the list's answer only, as when the Live view is answered from a cache.
  const listFromAnother = (get: Fetch): Fetch =>
    (async (url, init) => {
      const answer = await get(url, init);
      const header = (name: string): string | null => (name.toLowerCase() === 'x-katabatic-build' ? 'build-2' : answer.headers.get(name));
      return url === '/api/v0/events' ? { ...answer, headers: { get: header } } : answer;
    }) as Fetch;
  const other = setup({ list: seeded('"list-1"'), through: listFromAnother });
  other.poller.start();
  await tick(other);
  const held = other.poller.snapshot();
  other.server.listVersion = 2;
  await tick(other);
  assert.equal(other.poller.snapshot().updated, true);
  assert.equal(other.poller.snapshot().list, held.list);
});

test('a failed answer that names another build is still an update; one that names none is just a failure', async () => {
  const failing: Fetch = async () => ({ status: 500, headers: { get: () => 'build-2' }, json: async () => ({}) });
  const named = setup({ list: seeded('"list-1"'), through: () => failing });
  named.poller.start();
  await tick(named);
  assert.equal(named.poller.snapshot().updated, true);

  const bare = setup({ list: seeded('"list-1"'), through: () => async () => ({ status: 500, headers: { get: () => null }, json: async () => ({}) }) });
  bare.poller.start();
  await tick(bare);
  assert.equal(bare.poller.snapshot().updated, false);
  assert.equal(bare.poller.snapshot().current, false);
  assert.equal(bare.timers.pending.length, 1);
});

test('the page own list, arriving late, is the same check: another build or an unreadable list updates it', () => {
  const unreadable = setup();
  unreadable.poller.start();
  unreadable.poller.seedList({ kind: 'refused', why: 'unreadable' });
  assert.equal(unreadable.poller.snapshot().updated, true);
  assert.equal(unreadable.poller.snapshot().list, null);
  assert.equal(unreadable.notified.length, 1);
  assert.deepEqual(unreadable.timers.pending, []);

  const other = setup();
  other.poller.start();
  other.poller.seedList({ ...seeded('"list-1"'), build: 'build-2' });
  assert.equal(other.poller.snapshot().updated, true);
  assert.equal(other.poller.snapshot().list, null);

  const same = setup();
  same.poller.seedList({ ...seeded('"list-1"'), build: 'build-1' });
  assert.equal(same.poller.snapshot().updated, false);
  assert.equal(same.poller.snapshot().list?.kind, 'page');
});

test('the page is told when its own build has answered the Live view, even when the answer is not news', async () => {
  let answered = 0;
  const context = setup({ answered: () => answered++ });
  context.poller.start();
  await tick(context);
  assert.equal(answered, 1);
  await tick(context); // a 304
  assert.equal(answered, 2);

  context.server.down = true;
  await tick(context);
  assert.equal(answered, 2, 'a failure is no answer');
  context.server.down = false;

  context.server.bodies['/api/v0/live'] = { status: {} };
  context.server.liveVersion = 2;
  await tick(context);
  assert.equal(context.poller.snapshot().updated, true);
  assert.equal(answered, 2, 'an answer this build cannot read is not its own');
});

test('an answer from another build is not told as the page own build answering', async () => {
  let answered = 0;
  const context = setup({ answered: () => answered++ });
  context.poller.start();
  context.server.build = 'build-2';
  await tick(context);
  assert.equal(answered, 0);
});

test('a round whose list the page cannot read is not its own build answering, though the Live view was readable', async () => {
  let answered = 0;
  const context = setup({ list: seeded('"list-1"'), answered: () => answered++ });
  context.server.bodies['/api/v0/events'] = { events: 'x' };
  context.server.listVersion = 2;
  context.poller.start();
  await tick(context);
  assert.equal(context.poller.snapshot().updated, true);
  assert.equal(answered, 0);
});

test('after a navigation the list is asked for at the new address, naming only the version of the list now on show', async () => {
  const context = setup({ list: seeded('"list-1"'), live: decodeLive(fixture('live')) });
  context.poller.start();
  await tick(context);
  context.server.listVersion = 2;
  const told = context.notified.length;
  context.poller.navigate(parseQuery('?project=demo'), seeded('"list-2"'));
  assert.equal(context.notified.length, told + 1);
  assert.equal((context.poller.snapshot().list as { etag: string }).etag, '"list-2"');

  // Live names the version the new list is already of: nothing to ask.
  await tick(context);
  assert.deepEqual(urls(context.server), ['/api/v0/live', '/api/v0/live']);

  context.server.listVersion = 3;
  await tick(context);
  assert.deepEqual(context.server.requests.slice(2), [
    { url: '/api/v0/live', ifNoneMatch: '"live-1-2"' },
    { url: '/api/v0/events?project=demo', ifNoneMatch: '"list-2"' },
  ]);
});

test('an answer for the address the page has left, still in flight when it moved, is dropped', async () => {
  let release = (): void => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  const slowList = (get: Fetch): Fetch =>
    (async (url, init) => {
      if (url === '/api/v0/live') return get(url, init);
      await held;
      return get(url, init);
    }) as Fetch;
  const context = setup({ list: seeded('"list-1"'), live: decodeLive(fixture('live')), through: slowList });
  context.poller.start();
  await tick(context);
  context.server.listVersion = 2;
  context.timers.fire();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(urls(context.server).at(-1), '/api/v0/live');

  context.poller.navigate(parseQuery('?project=demo'), seeded('"list-9"'));
  release();
  await context.poller.idle();
  assert.equal((context.poller.snapshot().list as { etag: string }).etag, '"list-9"');
});

test('a page with no list asks for none, however the Live view says the versions moved', async () => {
  const context = setup({ live: decodeLive(fixture('live')), wantsList: false });
  context.poller.start();
  await tick(context);
  context.server.listVersion = 2;
  await tick(context);
  context.poller.versionMoved('"list-3"');
  await context.poller.idle();
  assert.deepEqual(urls(context.server), ['/api/v0/live', '/api/v0/live']);
  assert.equal(context.poller.snapshot().list, null);
});

const seededProjects = (etag: string): ProjectsAnswer => ({ kind: 'page', more: decodeProjects(fixture('projects')), etag });

test('the Projects facts are asked for when Live says their version moved, naming the version held, and not before', async () => {
  const context = setup({ live: decodeLive(fixture('live')), projects: seededProjects('"projects-1"'), wantsList: false, wantsProjects: true });
  context.poller.start();
  await tick(context);
  await tick(context);
  assert.deepEqual(urls(context.server), ['/api/v0/live', '/api/v0/live']);

  // A pause written to a Project's file moves the version; the next poll shows it.
  context.server.liveVersion = 2;
  context.server.projectsVersion = 2;
  await tick(context);
  assert.deepEqual(context.server.requests.slice(2), [
    { url: '/api/v0/live', ifNoneMatch: '"live-1-1"' },
    { url: '/api/v0/projects', ifNoneMatch: '"projects-1"' },
  ]);
  const shown = context.poller.snapshot().projects;
  assert.equal(shown?.kind === 'page' && shown.etag, '"projects-2"');
  assert.equal(context.poller.snapshot().list, null, 'the Events list is not asked for on the Projects page');
});

test('moving between the Events and Projects pages changes which list is asked for, each against what was shown of it', async () => {
  const context = setup({ list: seeded('"list-1"'), live: decodeLive(fixture('live')) });
  context.poller.start();
  await tick(context);
  context.poller.navigateProjects(seededProjects('"projects-1"'));
  assert.equal(context.poller.snapshot().projects?.kind, 'page');

  context.server.liveVersion = 2;
  context.server.listVersion = 2;
  context.server.projectsVersion = 2;
  await tick(context);
  assert.deepEqual(urls(context.server).slice(1), ['/api/v0/live', '/api/v0/projects']);

  context.poller.navigate(parseQuery(''), seeded('"list-2"'));
  context.server.liveVersion = 3;
  context.server.listVersion = 3;
  context.server.projectsVersion = 3;
  await tick(context);
  assert.deepEqual(urls(context.server).slice(3), ['/api/v0/live', '/api/v0/events']);
});

test('Projects facts answered 304 for the version Live names are not asked for again until Live names another', async () => {
  const asked: Array<string | undefined> = [];
  const notModified = (get: Fetch): Fetch =>
    (async (url, init) => {
      if (url !== '/api/v0/projects') return get(url, init);
      asked.push(init?.headers['If-None-Match']);
      return { status: 304, headers: { get: () => null }, json: async () => JSON.parse('') };
    }) as Fetch;
  const context = setup({ projects: seededProjects('"projects-1"'), wantsList: false, wantsProjects: true, through: notModified });
  context.server.projectsVersion = 2;
  context.poller.start();
  await tick(context);
  await tick(context);
  assert.deepEqual(asked, ['"projects-1"']);
  context.server.liveVersion = 2;
  context.server.projectsVersion = 3;
  await tick(context);
  assert.deepEqual(asked, ['"projects-1"', '"projects-1"']);
});

test('Projects facts a newer build answers in another shape make the page updated', async () => {
  const context = setup({ projects: seededProjects('"projects-1"'), wantsList: false, wantsProjects: true });
  context.server.bodies['/api/v0/projects'] = { projects: 'x' };
  context.server.projectsVersion = 2;
  context.poller.start();
  await tick(context);
  assert.equal(context.poller.snapshot().updated, true);
});

test('the Projects page\'s first answer, arriving after the poller started, is kept unless the poller already has one', () => {
  const late = setup({ wantsList: false, wantsProjects: true });
  late.poller.start();
  late.poller.seedProjects(seededProjects('"projects-1"'));
  assert.equal(late.notified.length, 1);
  late.poller.seedProjects({ kind: 'refused', why: 'failed' });
  assert.equal(late.poller.snapshot().projects?.kind, 'page');
});

test('Projects facts still in flight when the page left for Events and came back are dropped for the answer it came back with', async () => {
  let release = (): void => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  let out = false;
  const slowProjects = (get: Fetch): Fetch =>
    (async (url, init) => {
      if (url !== '/api/v0/projects') return get(url, init);
      out = true;
      await held;
      return get(url, init);
    }) as Fetch;
  const context = setup({ live: decodeLive(fixture('live')), projects: seededProjects('"projects-1"'), wantsList: false, wantsProjects: true, through: slowProjects });
  context.poller.start();
  await tick(context);
  context.server.liveVersion = 2;
  context.server.projectsVersion = 2;
  context.timers.fire();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(out, true);

  context.poller.navigate(parseQuery(''), seeded('"list-1"'));
  context.poller.navigateProjects(seededProjects('"projects-9"'));
  release();
  await context.poller.idle();
  const shown = context.poller.snapshot().projects;
  assert.equal(shown?.kind === 'page' && shown.etag, '"projects-9"');
});

const seededChild = (etag: string): ChildAnswer => ({ kind: 'page', child: decodeChild(fixture('child.running')), etag });
// The Live view the page was served with, at the versions the stub server first answers: what a real page carries beside its Child.
const servedLive = (): Live => decodeLive({ ...fixture('live'), versions: { events: '"list-1"', projects: '"projects-1"', history: '"history-1"' } });

test('a Child is asked for when Live says the events moved, naming the version held, and not before', async () => {
  const context = setup({ live: servedLive(), child: seededChild('"child-1"'), wantsChild: 'abc', wantsList: false });
  context.poller.start();
  await tick(context);
  await tick(context);
  // The page carried the Child, so it is held current at the events version the first Live view names: no ask for it.
  assert.deepEqual(urls(context.server), ['/api/v0/live', '/api/v0/live']);

  context.server.liveVersion = 2;
  context.server.listVersion = 2;
  context.server.childVersion = 2;
  await tick(context);
  assert.deepEqual(context.server.requests.slice(2), [
    { url: '/api/v0/live', ifNoneMatch: '"live-1-1"' },
    { url: '/api/v0/children/abc', ifNoneMatch: '"child-1"' },
  ]);
  const shown = context.poller.snapshot().child;
  assert.equal(shown?.kind === 'page' && shown.etag, '"child-2"');
  assert.equal(context.poller.snapshot().list, null, 'the Events list is not asked for on a Child page');
});

test('a Child is asked for again, with its version, about every 5 seconds even when the events have not moved, so a log that appears shows', async () => {
  const context = setup({ live: decodeLive(fixture('live')), child: seededChild('"child-1"'), wantsChild: 'abc', wantsList: false });
  context.poller.start();
  await tick(context);
  const childAsks = (): Array<{ url: string; ifNoneMatch: string | undefined }> => context.server.requests.filter((request) => request.url === '/api/v0/children/abc');
  assert.equal(childAsks().length, 1);

  // Only a log moved: Live's events version stays as it was.
  context.server.childVersion = 2;
  context.clock.now = 4999;
  await tick(context);
  assert.equal(childAsks().length, 1, 'not before the interval');

  context.clock.now = 5000;
  await tick(context);
  assert.deepEqual(childAsks().at(-1), { url: '/api/v0/children/abc', ifNoneMatch: '"child-1"' });
  const shown = context.poller.snapshot().child;
  assert.equal(shown?.kind === 'page' && shown.etag, '"child-2"');

  // Asked again only when another interval has gone by, answered "same" or not.
  await tick(context);
  assert.equal(childAsks().length, 2);
  context.clock.now = 10000;
  await tick(context);
  assert.deepEqual(childAsks().at(-1), { url: '/api/v0/children/abc', ifNoneMatch: '"child-2"' });
  assert.equal(childAsks().length, 3);

  context.view.visible = false;
  context.clock.now = 60000;
  context.poller.visibilityChanged();
  await context.poller.idle();
  assert.equal(childAsks().length, 3, 'a hidden page asks for nothing');
});

test('a Child that was not found is asked for again, with no version, when the events move', async () => {
  const context = setup({ live: decodeLive(fixture('live')), child: { kind: 'refused', why: 'not-found' }, wantsChild: 'abc', wantsList: false });
  context.poller.start();
  await tick(context);
  assert.deepEqual(context.server.requests[1], { url: '/api/v0/children/abc', ifNoneMatch: undefined });
  assert.equal(context.poller.snapshot().child?.kind, 'page');
});

test('a page that moved away from the Child, or to another, asks for no Child it left', async () => {
  const context = setup({ live: decodeLive(fixture('live')), child: seededChild('"child-1"'), wantsChild: 'abc', wantsList: false });
  context.poller.start();
  await tick(context);
  context.poller.navigateChild('def', seededChild('"child-1"'));
  context.server.liveVersion = 2;
  context.server.listVersion = 2;
  await tick(context);
  assert.deepEqual(urls(context.server).slice(2), ['/api/v0/live', '/api/v0/children/def']);
  context.poller.navigateProjects(seededProjects('"projects-1"'));
  context.server.liveVersion = 3;
  context.server.listVersion = 3;
  context.server.projectsVersion = 3;
  await tick(context);
  assert.deepEqual(urls(context.server).slice(4), ['/api/v0/live', '/api/v0/projects']);
});

test('a Child a newer build answers in another shape makes the page updated, and one that cannot be reached keeps what was shown', async () => {
  const context = setup({ live: decodeLive(fixture('live')), child: seededChild('"child-9"'), wantsChild: 'abc', wantsList: false });
  context.poller.start();
  await tick(context);
  context.server.liveVersion = 2;
  context.server.listVersion = 2;
  context.server.childVersion = 2;
  context.server.bodies['/api/v0/children/abc'] = { child: 'x' };
  await tick(context);
  assert.equal(context.poller.snapshot().updated, true);

  const down = setup({ live: decodeLive(fixture('live')), child: seededChild('"child-1"'), wantsChild: 'abc', wantsList: false, through: (get) => ((url, init) => (url.startsWith('/api/v0/children/') ? Promise.reject(new TypeError('Failed to fetch')) : get(url, init))) as Fetch });
  down.poller.start();
  await tick(down);
  assert.equal(down.poller.snapshot().child?.kind, 'page');
  assert.equal(down.poller.snapshot().current, false);
});

test('the Child page\'s first answer, arriving after the poller started, is kept unless the poller already has one', () => {
  const late = setup({ wantsList: false, wantsChild: 'abc' });
  late.poller.start();
  late.poller.seedChild('abc', seededChild('"child-1"'));
  assert.equal(late.notified.length, 1);
  late.poller.seedChild('abc', { kind: 'refused', why: 'failed' });
  assert.equal(late.poller.snapshot().child?.kind, 'page');
});

const seededHistory = (etag: string): HistoryAnswer => ({ kind: 'page', page: decodeHistory(fixture('history')), etag });

test('History is asked for when Live says its version moved, naming the version held, and not before', async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false });
  context.poller.start();
  await tick(context);
  await tick(context);
  assert.deepEqual(urls(context.server), ['/api/v0/live', '/api/v0/live']);

  context.server.liveVersion = 2;
  context.server.historyVersion = 2;
  await tick(context);
  assert.deepEqual(context.server.requests.slice(2), [
    { url: '/api/v0/live', ifNoneMatch: '"live-1-1"' },
    { url: '/api/v0/history', ifNoneMatch: '"history-1"' },
  ]);
  const shown = context.poller.snapshot().history;
  assert.equal(shown?.kind === 'page' && shown.etag, '"history-2"');
  assert.equal(context.poller.snapshot().list, null, 'the Events list is not asked for on the Ledger');

  // The events moving is no reason to ask for History.
  context.server.liveVersion = 3;
  context.server.listVersion = 2;
  await tick(context);
  assert.deepEqual(urls(context.server).slice(4), ['/api/v0/live']);
});

test('after a move to the Ledger at another query, History is asked for at that query, and for nothing else, when its version moves', async () => {
  const context = setup({ live: decodeLive(fixture('live')), list: seeded('"list-1"') });
  context.poller.start();
  await tick(context);
  context.server.historyVersion = 2;
  context.server.liveVersion = 2;
  await tick(context);
  assert.ok(!urls(context.server).some((url) => url.startsWith('/api/v0/history')), 'the Events page does not ask for History');

  context.poller.navigateHistory(parseQuery('?before=abc&look=nord'), seededHistory('"history-2"'));
  assert.equal((context.poller.snapshot().history as { etag: string }).etag, '"history-2"');
  // Live names the version the page is already of: nothing to ask, and nothing of the Events either.
  await tick(context);
  assert.deepEqual(urls(context.server).slice(-1), ['/api/v0/live']);
  const before = context.server.requests.length;

  context.server.historyVersion = 3;
  context.server.liveVersion = 3;
  await tick(context);
  assert.deepEqual(context.server.requests.slice(before), [
    { url: '/api/v0/live', ifNoneMatch: '"live-2-1-h2"' },
    { url: '/api/v0/history?before=abc', ifNoneMatch: '"history-2"' },
  ]);

  // Back on the Events page, History is let go.
  context.poller.navigate(parseQuery(''), seeded('"list-1"'));
  context.server.historyVersion = 4;
  context.server.liveVersion = 4;
  const seen = context.server.requests.length;
  await tick(context);
  assert.deepEqual(urls(context.server).slice(seen), ['/api/v0/live']);
});

test('History still in flight when the Ledger moved to another query is dropped for the answer it moved with', async () => {
  let release = (): void => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  const slow = (get: Fetch): Fetch =>
    (async (url, init) => {
      if (!url.startsWith('/api/v0/history')) return get(url, init);
      await held;
      return get(url, init);
    }) as Fetch;
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, through: slow });
  context.poller.start();
  await tick(context);
  context.server.liveVersion = 2;
  context.server.historyVersion = 2;
  context.timers.fire();
  await new Promise((resolve) => setTimeout(resolve, 0));

  context.poller.navigateHistory(parseQuery('?before=abc'), seededHistory('"history-9"'));
  release();
  await context.poller.idle();
  assert.equal((context.poller.snapshot().history as { etag: string }).etag, '"history-9"');
});

test('a move to the Ledger with an open Child asks for that Child at once, and draws it from its answer', async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false });
  context.poller.start();
  await tick(context);
  assert.ok(!urls(context.server).some((url) => url.startsWith('/api/v0/children/')), 'no Child is open');

  context.poller.navigateHistory(parseQuery('?open=abc'), seededHistory('"history-1"'));
  await context.poller.idle();
  assert.deepEqual(context.server.requests.at(-1), { url: '/api/v0/children/abc', ifNoneMatch: undefined });
  assert.equal(context.poller.snapshot().child?.kind, 'page');
});

test('a move of the Ledger that keeps the same Child open keeps its answer on show; one that drops or changes it does not', async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, child: seededChild('"child-1"'), wantsChild: 'abc' });
  context.poller.start();
  await tick(context);
  const held = context.poller.snapshot().child;
  const asked = context.server.requests.length;

  context.poller.navigateHistory(parseQuery('?open=abc&tab=stdout'), seededHistory('"history-1"'));
  await context.poller.idle();
  assert.equal(context.poller.snapshot().child, held, 'the open logs are not blanked');
  assert.equal(context.server.requests.length, asked, 'and nothing is asked for it');

  context.poller.navigateHistory(parseQuery('?open=def'), seededHistory('"history-1"'));
  assert.equal(context.poller.snapshot().child, null, 'another Child is not drawn from the one left');
  await context.poller.idle();
  assert.deepEqual(context.server.requests.at(-1), { url: '/api/v0/children/def', ifNoneMatch: undefined });

  context.poller.navigateHistory(parseQuery(''), seededHistory('"history-1"'));
  assert.equal(context.poller.snapshot().child, null);
  const closed = context.server.requests.length;
  context.server.liveVersion = 2;
  context.server.listVersion = 2;
  await tick(context);
  assert.ok(!urls(context.server).slice(closed).some((url) => url.startsWith('/api/v0/children/')), 'a closed Child is asked for no more');
});

test('one move of the Ledger to no open Child tells the subscriber once, with both the Child and History it moved to', async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, child: seededChild('"child-1"'), wantsChild: 'abc' });
  context.poller.start();
  await tick(context);
  const told = context.notified.length;

  context.poller.navigateHistory(parseQuery(''), seededHistory('"history-2"'));
  assert.equal(context.notified.length, told + 1);
  const closed = context.notified.at(-1)!;
  assert.equal(closed.child, null);
  assert.equal((closed.history as { etag: string }).etag, '"history-2"');
  await context.poller.idle();
  assert.equal(context.notified.length, told + 1, 'closing leaves nothing more to tell');
});

test('an open that is not a plain id asks for no Child', async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false });
  context.poller.start();
  await tick(context);
  context.poller.navigateHistory(parseQuery('?open=a%2Fb'), seededHistory('"history-1"'));
  context.server.liveVersion = 2;
  context.server.listVersion = 2;
  await tick(context);
  assert.ok(!urls(context.server).some((url) => url.startsWith('/api/v0/children/')));
  assert.equal(context.poller.snapshot().child, null);
});

test('a poller started on the Ledger with an open Child asks for it in its first round', async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, wantsChild: 'abc' });
  context.poller.start();
  await tick(context);
  assert.deepEqual(urls(context.server), ['/api/v0/live', '/api/v0/children/abc']);
  assert.equal(context.poller.snapshot().child?.kind, 'page');
});

test('History is not asked for again for the version Live names; unreadable History updates the page; a late first answer is kept only if none came', async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-0"'), wantsHistory: true, wantsList: false });
  context.poller.start();
  await tick(context);
  // The held tag differs from the one Live names, so it is asked for once.
  assert.equal(urls(context.server).filter((url) => url.startsWith('/api/v0/history')).length, 1);
  await tick(context);
  assert.equal(urls(context.server).filter((url) => url.startsWith('/api/v0/history')).length, 1);

  const other = setup({ live: decodeLive(fixture('live')), wantsHistory: true, wantsList: false });
  other.server.bodies['/api/v0/history'] = { nonsense: true };
  other.poller.start();
  await tick(other);
  assert.equal(other.poller.snapshot().updated, true);

  const late = setup({ wantsHistory: true, wantsList: false });
  late.poller.seedHistory(seededHistory('"history-5"'));
  late.poller.seedHistory(seededHistory('"history-6"'));
  assert.equal((late.poller.snapshot().history as { etag: string }).etag, '"history-5"');
});

const OLDER = '01945f2c-0000-7000-8000-000000000001';

test('loading older asks for the page before the older cursor, then for everything through its last Child, and shows that deeper page', async () => {
  const deepened: string[] = [];
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, deepened: (next) => deepened.push(next.segments.join('&')) });
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(context.server.requests, [
    { url: `/api/v0/history?before=${OLDER}`, ifNoneMatch: undefined },
    { url: `/api/v0/history?through=${OLDER}`, ifNoneMatch: undefined },
  ]);
  assert.deepEqual(deepened, [`through=${OLDER}`]);
  assert.equal((context.poller.snapshot().history as { etag: string }).etag, '"history-1"');
  assert.equal(context.notified.length, 1);
});

test('a load asked for while one is out asks for nothing more', async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false });
  context.poller.loadOlder();
  context.poller.loadOlder();
  await context.poller.idle();
  assert.equal(context.server.requests.length, 2);
});

test('a load that failed is not asked again at once, nor while the Dashboard is down, but is at the next poll once it answers', async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false });
  context.poller.start();
  context.server.down = true;
  context.poller.loadOlder();
  await context.poller.idle();
  assert.equal(context.poller.snapshot().current, false);
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(urls(context.server), [`/api/v0/history?before=${OLDER}`]);

  await tick(context);
  assert.deepEqual(urls(context.server).slice(1), ['/api/v0/live']);

  context.server.down = false;
  context.clock.now = 1000;
  await tick(context);
  assert.deepEqual(urls(context.server).slice(2), ['/api/v0/live', `/api/v0/history?before=${OLDER}`, `/api/v0/history?through=${OLDER}`]);
  assert.equal(context.poller.snapshot().current, true);
  assert.equal(context.timers.pending.length, 1);
});

test('a load that failed is asked again no sooner than one poll period after the failure, whenever in the period the poll ticks', async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false });
  const askedFor = (kind: 'before' | 'through'): number => urls(context.server).filter((url) => url.startsWith(`/api/v0/history?${kind}`)).length;
  context.poller.start();
  context.clock.now = 900;
  context.server.down = true;
  context.poller.loadOlder();
  await context.poller.idle();
  context.server.down = false;
  assert.equal(askedFor('before'), 1);

  context.clock.now = 1000;
  await tick(context);
  assert.equal(askedFor('before'), 1, 'the next tick is only 100ms after the failure');

  context.clock.now = 1900;
  await tick(context);
  assert.equal(askedFor('before'), 2);
  assert.equal(askedFor('through'), 1);
});

test('an older page with no Child to go through is not asked for again, and no deeper page is asked', async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false });
  context.server.bodies[`/api/v0/history?before=${OLDER}`] = { ...fixture('history'), rows: [], older: OLDER };
  context.poller.loadOlder();
  await context.poller.idle();
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(urls(context.server), [`/api/v0/history?before=${OLDER}`]);
});

test('at the end of History, or at its depth cap, nothing is asked for', async () => {
  for (const ended of [{ older: null }, { capped: true }]) {
    const page = decodeHistory({ ...fixture('history'), ...ended });
    const context = setup({ live: decodeLive(fixture('live')), history: { kind: 'page', page, etag: '"history-1"' }, wantsHistory: true, wantsList: false });
    context.poller.loadOlder();
    await context.poller.idle();
    assert.deepEqual(context.server.requests, []);
  }
});

test('a load still out when the page moved on is dropped, and a failure of it is not asked for again', async () => {
  let release = (): void => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  const slow = (get: Fetch): Fetch =>
    (async (url, init) => {
      if (url.startsWith('/api/v0/history')) await held;
      return get(url, init);
    }) as Fetch;
  const deepened: PageQuery[] = [];
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, through: slow, deepened: (next) => deepened.push(next) });
  const before = context.poller.snapshot().history;
  context.poller.loadOlder();
  await new Promise((resolve) => setTimeout(resolve, 0));
  context.poller.navigate(parseQuery(''), seeded('"list-1"'));
  context.server.down = true;
  release();
  await context.poller.idle();
  assert.deepEqual(deepened, []);
  assert.equal(context.poller.snapshot().history, before);
  assert.equal(context.poller.snapshot().current, true);
});

test('a load from an old bookmark at before= keeps that before= in the deeper ask and in the address it reports', async () => {
  const deepened: string[] = [];
  const context = setup({ query: '?before=X', live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, deepened: (next) => deepened.push(next.segments.join('&')) });
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(urls(context.server), [`/api/v0/history?before=${OLDER}`, `/api/v0/history?before=X&through=${OLDER}`]);
  assert.deepEqual(deepened, [`before=X&through=${OLDER}`]);
});

test('a load still out when only the open Child changed is asked for again, as its marker reports no change to make it so', async () => {
  let release = (): void => {};
  let held = new Promise<void>((resolve) => (release = resolve));
  const slow = (get: Fetch): Fetch =>
    (async (url, init) => {
      if (url.startsWith('/api/v0/history')) await held;
      return get(url, init);
    }) as Fetch;
  const deepened: string[] = [];
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, through: slow, deepened: (next) => deepened.push(next.segments.join('&')) });
  context.poller.loadOlder();
  await new Promise((resolve) => setTimeout(resolve, 0));
  context.poller.navigateHistory(parseQuery('?open=abc'), seededHistory('"history-1"'));
  held = Promise.resolve();
  release();
  await context.poller.idle();
  assert.deepEqual(deepened, [`open=abc&through=${OLDER}`]);
});

const childRow = (id: string | null) => ({ ...fixture('history').rows[0], id });

test('a load that added Children says how many, once, after showing them', async () => {
  const said: string[] = [];
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, loadedOlder: (text) => said.push(text) });
  const rows = fixture('history').rows;
  context.server.bodies[`/api/v0/history?through=${OLDER}`] = { ...fixture('history'), rows: [...rows, childRow('older-1')] };
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(said, ['Loaded 1 older Child.']);
});

test('a load counts only the Children not already on show, and says why no more will load when the page is capped or at its end', async () => {
  const said: string[] = [];
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, loadedOlder: (text) => said.push(text) });
  const rows = fixture('history').rows;
  context.server.bodies[`/api/v0/history?through=${OLDER}`] = { ...fixture('history'), rows: [...rows, childRow('older-1'), childRow('older-2')], capped: true };
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(said, ['Loaded 2 older Children. History shows at most 1000 Children at once.']);

  const ended: string[] = [];
  const last = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, loadedOlder: (text) => ended.push(text) });
  last.server.bodies[`/api/v0/history?through=${OLDER}`] = { ...fixture('history'), rows: [...rows, childRow('older-1')], older: null };
  last.poller.loadOlder();
  await last.poller.idle();
  assert.deepEqual(ended, ['Loaded 1 older Child. No older Child.']);
});

test('a load that brought nothing new says only why no more will load, and says nothing when there is nothing to say', async () => {
  const said: string[] = [];
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, loadedOlder: (text) => said.push(text) });
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(said, []);
});

test('an older page with no Child to go through says there is no older Child, once', async () => {
  const said: string[] = [];
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, loadedOlder: (text) => said.push(text) });
  context.server.bodies[`/api/v0/history?before=${OLDER}`] = { ...fixture('history'), rows: [], older: OLDER };
  context.poller.loadOlder();
  await context.poller.idle();
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(said, ['No older Child.']);
});

test('a load that failed to be answered says nothing, as History did not end', async () => {
  for (const failing of [`/api/v0/history?before=${OLDER}`, `/api/v0/history?through=${OLDER}`]) {
    const said: string[] = [];
    const failOne = (get: Fetch): Fetch => ((url, init) => (url === failing ? Promise.reject(new TypeError('Failed to fetch')) : get(url, init))) as Fetch;
    const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, through: failOne, loadedOlder: (text) => said.push(text) });
    context.poller.loadOlder();
    await context.poller.idle();
    assert.deepEqual(said, [], failing);
  }
});

test('a Child that finished meanwhile and came with the deeper page is not counted as an older Child', async () => {
  const said: string[] = [];
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false, loadedOlder: (text) => said.push(text) });
  const rows = fixture('history').rows;
  context.server.bodies[`/api/v0/history?through=${OLDER}`] = { ...fixture('history'), rows: [childRow('newer-1'), ...rows, childRow('older-1')] };
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(said, ['Loaded 1 older Child.']);
});

test('a Child with no id already on show is not counted as added when the deeper page shows it again', async () => {
  const said: string[] = [];
  const rows = [...fixture('history').rows, childRow(null)];
  const shown: HistoryAnswer = { kind: 'page', page: decodeHistory({ ...fixture('history'), rows }), etag: '"history-1"' };
  const context = setup({ live: decodeLive(fixture('live')), history: shown, wantsHistory: true, wantsList: false, loadedOlder: (text) => said.push(text) });
  context.server.bodies[`/api/v0/history?through=${OLDER}`] = { ...fixture('history'), rows: [...rows, childRow('older-1')] };
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(said, ['Loaded 1 older Child.']);
});

const EVENTS_OLDER = '01945f2c-0000-7000-8000-0000000000a1';
const LAST_EVENT = '01945f2c-0000-7000-8000-000000000001';
const seededEvents = (etag: string, over: Record<string, unknown> = {}): FeedAnswer => ({
  kind: 'page',
  page: decodeEventsPage({ ...fixture('events'), older: EVENTS_OLDER, ...over }),
  etag,
});
const eventsUrl = (query: string): string => `/api/v0/events?${query}`;

test('loading older Events asks for the page before the older cursor, then for everything through its last event, with no ETag', async () => {
  const deepened: string[] = [];
  const context = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"'), deepened: (next) => deepened.push(next.segments.join('&')) });
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(context.server.requests, [
    { url: eventsUrl(`before=${EVENTS_OLDER}`), ifNoneMatch: undefined },
    { url: eventsUrl(`through=${LAST_EVENT}`), ifNoneMatch: undefined },
  ]);
  assert.deepEqual(deepened, [`through=${LAST_EVENT}`]);
  assert.equal((context.poller.snapshot().list as { etag: string }).etag, '"list-1"');
  assert.equal(context.notified.length, 1);
});

const eventAt = (id: string) => ({ ...fixture('events').events[0], id });

test('a load of older Events asked for while one is out asks for nothing more', async () => {
  const context = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"') });
  context.poller.loadOlder();
  context.poller.loadOlder();
  await context.poller.idle();
  assert.equal(context.server.requests.length, 2);
});

test('a load of older Events that failed is silent, is not asked again at once, and is asked again at the next poll a period on', async () => {
  const said: string[] = [];
  const context = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"'), loadedOlder: (text) => said.push(text) });
  context.poller.start();
  context.server.down = true;
  context.poller.loadOlder();
  await context.poller.idle();
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(urls(context.server), [eventsUrl(`before=${EVENTS_OLDER}`)]);
  assert.deepEqual(said, []);

  context.clock.now = 500;
  await tick(context);
  assert.deepEqual(urls(context.server).slice(1), ['/api/v0/live']);

  context.server.down = false;
  context.clock.now = 1000;
  await tick(context);
  assert.deepEqual(urls(context.server).slice(2), ['/api/v0/live', eventsUrl(`before=${EVENTS_OLDER}`), eventsUrl(`through=${LAST_EVENT}`)]);
  assert.equal(context.poller.snapshot().current, true);
});

test('at the end of Events, or at its cap, nothing is asked for', async () => {
  for (const ended of [{ older: null }, { capped: true }]) {
    const context = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"', ended) });
    context.poller.loadOlder();
    await context.poller.idle();
    assert.deepEqual(context.server.requests, []);
  }
});

test('a load of older Events says how many it added, then why no more will load, and is silent when it added nothing', async () => {
  const said: string[] = [];
  const events = fixture('events').events;
  const context = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"'), loadedOlder: (text) => said.push(text) });
  context.server.bodies[eventsUrl(`through=${LAST_EVENT}`)] = { ...fixture('events'), events: [...events, eventAt('older-1')], older: 'older-1' };
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(said, ['Loaded 1 older event.']);

  const ended: string[] = [];
  const last = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"'), loadedOlder: (text) => ended.push(text) });
  last.server.bodies[eventsUrl(`through=${LAST_EVENT}`)] = { ...fixture('events'), events: [...events, eventAt('older-1'), eventAt('older-2')], older: null };
  last.poller.loadOlder();
  await last.poller.idle();
  assert.deepEqual(ended, ['Loaded 2 older events. No older events.']);

  const capped: string[] = [];
  const full = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"'), loadedOlder: (text) => capped.push(text) });
  full.server.bodies[eventsUrl(`through=${LAST_EVENT}`)] = { ...fixture('events'), events: [...events, eventAt('older-1')], older: 'older-1', capped: true };
  full.poller.loadOlder();
  await full.poller.idle();
  assert.deepEqual(capped, ['Loaded 1 older event. Events shows at most 1000 events at once.']);

  const none: string[] = [];
  const nothing = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"'), loadedOlder: (text) => none.push(text) });
  nothing.server.bodies[eventsUrl(`through=${LAST_EVENT}`)] = { ...fixture('events'), older: 'still-older' };
  nothing.poller.loadOlder();
  await nothing.poller.idle();
  assert.deepEqual(none, []);
});

test('an older Events page with no event to go through says there is no older event, once, and is not asked for again', async () => {
  const said: string[] = [];
  const context = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"'), loadedOlder: (text) => said.push(text) });
  context.server.bodies[eventsUrl(`before=${EVENTS_OLDER}`)] = { ...fixture('events'), events: [], older: EVENTS_OLDER };
  context.poller.loadOlder();
  await context.poller.idle();
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(urls(context.server), [eventsUrl(`before=${EVENTS_OLDER}`)]);
  assert.deepEqual(said, ['No older events.']);
});

test('a cursor found to name no event under one Events address is asked for again under another', async () => {
  const context = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"') });
  context.server.bodies[eventsUrl(`before=${EVENTS_OLDER}`)] = { ...fixture('events'), events: [], older: EVENTS_OLDER };
  context.poller.loadOlder();
  await context.poller.idle();
  assert.deepEqual(urls(context.server), [eventsUrl(`before=${EVENTS_OLDER}`)]);

  context.poller.navigate(parseQuery('?project=demo'), seededEvents('"list-2"'));
  context.poller.loadOlder();
  await context.poller.idle();
  const asked = urls(context.server).slice(1);
  assert.ok(asked.length > 0 && asked[0].includes('project=demo'), `asked again under the new address, got ${JSON.stringify(asked)}`);
});

test('the poll of Events at a deeper address asks at it, naming the version held, so the loaded events stay', async () => {
  const events = fixture('events').events;
  const context = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"') });
  context.server.bodies[eventsUrl(`through=${LAST_EVENT}`)] = { ...fixture('events'), events: [...events, eventAt('older-1')], older: 'older-1' };
  context.poller.start();
  context.poller.loadOlder();
  await context.poller.idle();
  assert.equal((context.poller.snapshot().list as { page: { events: unknown[] } }).page.events.length, events.length + 1);

  context.server.listVersion = 2;
  await tick(context);
  assert.deepEqual(context.server.requests.slice(2), [
    { url: '/api/v0/live', ifNoneMatch: undefined },
    { url: eventsUrl(`through=${LAST_EVENT}`), ifNoneMatch: '"list-1"' },
  ]);
});

test('a load of older Events still out when the page moved on is dropped', async () => {
  let release = (): void => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  const slow = (get: Fetch): Fetch =>
    (async (url, init) => {
      if (url.startsWith('/api/v0/events')) await held;
      return get(url, init);
    }) as Fetch;
  const deepened: PageQuery[] = [];
  const context = setup({ live: decodeLive(fixture('live')), list: seededEvents('"list-1"'), through: slow, deepened: (next) => deepened.push(next) });
  context.poller.loadOlder();
  await new Promise((resolve) => setTimeout(resolve, 0));
  const moved = seededEvents('"list-1"', { older: null });
  context.poller.navigate(parseQuery('?project=demo'), moved);
  release();
  await context.poller.idle();
  assert.deepEqual(deepened, []);
  assert.equal(context.poller.snapshot().list, moved);
});

test("History's generation holds through a Live refresh and moves with a filter move, an older load, or a page left", async () => {
  const context = setup({ live: decodeLive(fixture('live')), history: seededHistory('"history-1"'), wantsHistory: true, wantsList: false });
  const generation = (): number => context.poller.snapshot().historyGeneration;
  const first = generation();
  context.poller.start();

  context.server.liveVersion = 2;
  context.server.historyVersion = 2;
  await tick(context);
  assert.equal((context.poller.snapshot().history as { etag: string }).etag, '"history-2"');
  assert.equal(generation(), first, 'a Live refresh is the same generation');

  context.poller.navigateHistory(parseQuery('?before=abc'), seededHistory('"history-2"'));
  const moved = generation();
  assert.ok(moved !== first, 'a filter move is another');

  context.poller.loadOlder();
  await context.poller.idle();
  assert.ok(generation() !== moved, 'an older load is another');

  const loaded = generation();
  context.poller.navigate(parseQuery(''), seeded('"list-1"'));
  assert.ok(generation() !== loaded, 'a page left is another');
});
