import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import type { Fetch } from './fetch.ts';
import { createRouter, movedPage, pagePath } from './router.ts';

const fixture = (name: string): any =>
  JSON.parse(readFileSync(new URL(`../../../../../tests/fixtures/dashboard-api/${name}.json`, import.meta.url), 'utf8'));

test('only a same-origin /events or /projects address is one the page moves to itself', () => {
  const origin = 'http://dash.test';
  assert.deepEqual(movedPage('/events?project=demo', origin), { path: '/events', search: '?project=demo' });
  assert.deepEqual(movedPage('/events', origin), { path: '/events', search: '' });
  assert.deepEqual(movedPage('http://dash.test/events?size=2', origin), { path: '/events', search: '?size=2' });
  assert.deepEqual(movedPage('/projects', origin), { path: '/projects', search: '' });
  assert.deepEqual(movedPage('/projects?look=nord', origin), { path: '/projects', search: '?look=nord' });
  assert.equal(movedPage('http://other.test/events', origin), null);
  assert.equal(movedPage('http://other.test/projects', origin), null);
  assert.equal(movedPage('/', origin), null);
  assert.equal(movedPage('/events/more', origin), null);
  assert.equal(movedPage('/projects/more', origin), null);
  assert.equal(movedPage('/events?size=2#top', origin), null);
  // The Ledger links to a card by its name: that is an ordinary load, which scrolls to it.
  assert.equal(movedPage('/projects#demo', origin), null);
  assert.equal(movedPage('#top', origin), null);
});

test('a relative address is resolved against the document, as the browser follows it', () => {
  const base = 'http://dash.test/events?project=demo';
  assert.deepEqual(movedPage('?size=2', base), { path: '/events', search: '?size=2' });
  assert.deepEqual(movedPage('events?size=2', base), { path: '/events', search: '?size=2' });
  assert.deepEqual(movedPage('projects', base), { path: '/projects', search: '' });
  assert.deepEqual(movedPage('?look=nord', 'http://dash.test/projects'), { path: '/projects', search: '?look=nord' });
});

test('the Ledger at / is a page the app moves to only once the Dashboard offers no actions', () => {
  const origin = 'http://dash.test';
  assert.deepEqual(movedPage('/', origin, true), { path: '/', search: '' });
  assert.deepEqual(movedPage('/?before=abc&project=demo', origin, true), { path: '/', search: '?before=abc&project=demo' });
  assert.deepEqual(movedPage('http://dash.test/?look=nord', origin, true), { path: '/', search: '?look=nord' });
  assert.equal(movedPage('/', origin, false), null);
  assert.equal(movedPage('/', origin), null);
  assert.equal(movedPage('http://other.test/', origin, true), null);
  assert.equal(movedPage('/#top', origin, true), null);
  assert.equal(pagePath('/', true), '/');
  assert.equal(pagePath('/', false), null);
  // The other pages are the same either way.
  assert.deepEqual(movedPage('/events', origin, true), { path: '/events', search: '' });
});

/** A server for the list whose answers are held until the test lets each go. */
function heldServer() {
  const server = {
    urls: [] as string[],
    release: [] as Array<() => void>,
    get: ((url) => {
      server.urls.push(url);
      return new Promise((resolve) => {
        server.release.push(() =>
          resolve({
            status: 200,
            headers: { get: (name: string) => (name.toLowerCase() === 'etag' ? `"for ${url}"` : null) },
            json: async () => fixture('events'),
          }),
        );
      });
    }) as Fetch,
  };
  return server;
}

test('a navigation arrives with the query it asked for and the list answered to it', async () => {
  const server = heldServer();
  const router = createRouter({ get: server.get });
  const arriving = router.navigate('?project=demo', null);
  assert.deepEqual(server.urls, ['/api/v0/events?project=demo']);
  server.release[0]!();
  const arrived = await arriving;
  assert.deepEqual(arrived?.query.segments, ['project=demo']);
  assert.equal(arrived?.list.kind, 'page');
  assert.equal(arrived?.list.kind === 'page' && arrived.list.etag, '"for /api/v0/events?project=demo"');
});

test('when a second navigation starts before the first is answered, only the second arrives', async () => {
  const server = heldServer();
  const router = createRouter({ get: server.get });
  const first = router.navigate('?project=a', null);
  const second = router.navigate('?project=b', null);
  // The first is answered last, as a slow answer is.
  server.release[1]!();
  assert.deepEqual((await second)?.query.segments, ['project=b']);
  server.release[0]!();
  assert.equal(await first, null);
});

/** A server for the list that answers at once with the version it is told to be at. */
function answeringServer(version: { tag: string }) {
  const server = {
    urls: [] as string[],
    get: (async (url) => {
      server.urls.push(url);
      return {
        status: 200,
        headers: { get: (name: string) => (name.toLowerCase() === 'etag' ? version.tag : null) },
        json: async () => fixture('events'),
      };
    }) as Fetch,
  };
  return server;
}

test('a prefetched page answers a click while the list is still of its version, and not once it has moved', async () => {
  const version = { tag: '"v1"' };
  const server = answeringServer(version);
  const router = createRouter({ get: server.get });
  await router.prefetch('?project=demo', '"v1"');
  assert.equal((await router.navigate('?project=demo', '"v1"'))?.list.kind, 'page');
  assert.equal(server.urls.length, 1);

  version.tag = '"v2"';
  const moved = await router.navigate('?project=demo', '"v2"');
  assert.equal(server.urls.length, 2);
  assert.equal(moved?.list.kind === 'page' && moved.list.etag, '"v2"');
  await router.navigate('?project=demo', '"v2"');
  assert.equal(server.urls.length, 2);
});

test('a page already being asked for is not asked for twice; a click awaits that request', async () => {
  const server = heldServer();
  const router = createRouter({ get: server.get });
  const first = router.prefetch('?project=demo', '"v1"');
  void router.prefetch('?project=demo', '"v1"');
  const clicked = router.navigate('?project=demo', '"v1"');
  assert.deepEqual(server.urls, ['/api/v0/events?project=demo']);
  server.release[0]!();
  await first;
  assert.deepEqual((await clicked)?.query.segments, ['project=demo']);
  assert.equal(server.urls.length, 1);
});

test('only the most recently used pages are kept', async () => {
  const server = answeringServer({ tag: '"v1"' });
  const router = createRouter({ get: server.get, keep: 2 });
  for (const search of ['?project=a', '?project=b']) await router.prefetch(search, '"v1"');
  await router.navigate('?project=a', '"v1"');
  await router.prefetch('?project=c', '"v1"');
  assert.equal(server.urls.length, 3);
  await router.navigate('?project=a', '"v1"');
  await router.navigate('?project=c', '"v1"');
  assert.equal(server.urls.length, 3);
  await router.navigate('?project=b', '"v1"');
  assert.equal(server.urls.length, 4);
});

test('a page remembered as it was left answers a later navigation at its version, with no request', async () => {
  const server = answeringServer({ tag: '"v1"' });
  const router = createRouter({ get: server.get });
  const onShow = (await createRouter({ get: server.get }).navigate('?size=2', '"v1"'))!.list;
  server.urls.length = 0;
  router.remember('?size=2', onShow);
  assert.equal((await router.navigate('?size=2', '"v1"'))?.list, onShow);
  assert.equal(server.urls.length, 0);
  await router.navigate('?size=2', '"v2"');
  assert.equal(server.urls.length, 1);
  router.remember('?size=3', { kind: 'refused', why: 'failed' });
  await router.navigate('?size=3', '"v2"');
  assert.equal(server.urls.length, 2);
});

test('a navigation still waiting for its page is dropped when the page returns to where it is', async () => {
  const server = heldServer();
  const router = createRouter({ get: server.get });
  const waiting = router.navigate('?project=demo', null);
  router.cancel();
  server.release[0]!();
  assert.equal(await waiting, null);
});

/** A server for both lists, each at its own version. */
function bothServer(versions: { events: string; projects: string }) {
  const server = {
    urls: [] as string[],
    get: (async (url) => {
      server.urls.push(url);
      const projects = url === '/api/v0/projects';
      return {
        status: 200,
        headers: { get: (name: string) => (name.toLowerCase() === 'etag' ? (projects ? versions.projects : versions.events) : null) },
        json: async () => fixture(projects ? 'projects' : 'events'),
      };
    }) as Fetch,
  };
  return server;
}

test('a navigation to /projects asks for the Projects facts and arrives as the Projects page', async () => {
  const server = bothServer({ events: '"e1"', projects: '"p1"' });
  const router = createRouter({ get: server.get });
  const arrived = await router.navigate('?look=nord', '"p1"', '/projects');
  assert.deepEqual(server.urls, ['/api/v0/projects']);
  assert.equal(arrived?.path, '/projects');
  assert.deepEqual(arrived?.query.segments, ['look=nord']);
  assert.equal(arrived?.list.kind === 'page' && arrived.list.etag, '"p1"');
});

test('pages are held by address, so the same query on another page is another page', async () => {
  const server = bothServer({ events: '"e1"', projects: '"p1"' });
  const router = createRouter({ get: server.get });
  await router.prefetch('?look=nord', '"e1"');
  await router.prefetch('?look=nord', '"p1"', '/projects');
  assert.deepEqual(server.urls, ['/api/v0/events', '/api/v0/projects']);
  // Each is held at its own version, which the other's would not satisfy.
  assert.equal((await router.navigate('?look=nord', '"e1"'))?.path, '/events');
  assert.equal((await router.navigate('?look=nord', '"p1"', '/projects'))?.path, '/projects');
  assert.equal(server.urls.length, 2);
  await router.navigate('?look=nord', '"p2"', '/projects');
  assert.equal(server.urls.length, 3);
});

test('a Projects page remembered as it was left answers a later navigation at its version', async () => {
  const server = bothServer({ events: '"e1"', projects: '"p1"' });
  const router = createRouter({ get: server.get });
  const onShow = (await createRouter({ get: server.get }).navigate('', '"p1"', '/projects'))!.list;
  server.urls.length = 0;
  router.remember('', onShow, '/projects');
  assert.equal((await router.navigate('', '"p1"', '/projects'))?.list, onShow);
  assert.equal(server.urls.length, 0);
});

test('the Projects resource has no query, so addresses differing only in settings share one fetch and one held page', async () => {
  const server = bothServer({ events: '"e1"', projects: '"p1"' });
  const router = createRouter({ get: server.get });
  await Promise.all([router.prefetch('?look=nord', null, '/projects'), router.prefetch('?live=0', null, '/projects')]);
  assert.deepEqual(server.urls, ['/api/v0/projects']);
  const arrived = await router.navigate('?live=0&look=dusk', '"p1"', '/projects');
  assert.equal(server.urls.length, 1);
  assert.deepEqual(arrived?.query.segments, ['live=0', 'look=dusk']);
  // Events stays held by address, since its query picks the rows.
  await router.prefetch('?size=2', '"e1"');
  await router.prefetch('?size=3', '"e1"');
  assert.equal(server.urls.length, 3);
});

test('a /child/<id> address with a plain id is one the page moves to itself, with its query', () => {
  const origin = 'http://dash.test';
  assert.deepEqual(movedPage('/child/abc-1.2_x~y:z', origin), { path: '/child/abc-1.2_x~y:z', search: '' });
  assert.deepEqual(movedPage('/child/abc?tab=1&log=raw', origin), { path: '/child/abc', search: '?tab=1&log=raw' });
  assert.deepEqual(movedPage('?tab=2', 'http://dash.test/child/abc'), { path: '/child/abc', search: '?tab=2' });
  assert.equal(movedPage('/child/', origin), null);
  assert.equal(movedPage('/child', origin), null);
  assert.equal(movedPage('/child/a/b', origin), null);
  // An id the server would not take as plain stays an ordinary load.
  assert.equal(movedPage('/child/a%20b', origin), null);
  assert.equal(movedPage('/child/a;b', origin), null);
  assert.equal(movedPage('/child/abc#logs', origin), null);
  assert.equal(movedPage('http://other.test/child/abc', origin), null);
});

/** A server for Children that answers at once, naming each answer by how many have been given. */
function childServer(unknown: string[] = []) {
  const server: { urls: string[]; get: Fetch } = {
    urls: [],
    get: (async (url) => {
      server.urls.push(url);
      if (unknown.some((id) => url.endsWith(`/${id}`))) return { status: 404, headers: { get: () => null }, json: async () => ({ error: 'not-found' }) };
      return {
        status: 200,
        headers: { get: (name: string) => (name.toLowerCase() === 'etag' ? `"child-${server.urls.length}"` : null) },
        json: async () => fixture('child.running'),
      };
    }) as Fetch,
  };
  return server;
}

test('a Child page arrives with the query it asked for, and is held for the version of the events it was current at', async () => {
  const server = childServer();
  const router = createRouter({ get: server.get });
  const arrived = await router.navigate('?tab=1', '"events-1"', '/child/abc');
  assert.deepEqual(server.urls, ['/api/v0/children/abc']);
  assert.equal(arrived?.path, '/child/abc');
  assert.deepEqual(arrived?.query.segments, ['tab=1']);
  assert.equal(arrived?.list.kind, 'page');
  // Another tab of the same Child is the same page: nothing is asked while the events are at the version it was current at.
  await router.navigate('?tab=2', '"events-1"', '/child/abc');
  assert.equal(server.urls.length, 1);
  await router.navigate('', '"events-2"', '/child/abc');
  assert.equal(server.urls.length, 2);
  // A Child is held under its own address.
  await router.navigate('', '"events-2"', '/child/other');
  assert.deepEqual(server.urls.slice(2), ['/api/v0/children/other']);
});

test('a Child no one has started is an answer, not held, and is asked for again', async () => {
  const server = childServer(['gone']);
  const router = createRouter({ get: server.get });
  const arrived = await router.navigate('', '"events-1"', '/child/gone');
  assert.deepEqual(arrived?.list, { kind: 'refused', why: 'not-found', build: null });
  await router.navigate('', '"events-1"', '/child/gone');
  assert.equal(server.urls.length, 2);
});

test('a Child page left is remembered at the version the page knew it by, and prefetch skips one that is held', async () => {
  const server = childServer();
  const router = createRouter({ get: server.get });
  const first = await router.navigate('', null, '/child/abc');
  assert.equal(first?.list.kind, 'page');
  await router.prefetch('', '"events-1"', '/child/abc');
  assert.equal(server.urls.length, 2);
  router.remember('', { kind: 'page', child: (first!.list as any).child, etag: '"x"' }, '/child/abc', '"events-5"');
  await router.prefetch('', '"events-5"', '/child/abc');
  await router.navigate('?tab=1', '"events-5"', '/child/abc');
  assert.equal(server.urls.length, 2);
});

/** A server for History that answers at once, naming every answer `"h1"`. */
function historyServer() {
  const server = {
    urls: [] as string[],
    get: (async (url) => {
      server.urls.push(url);
      return { status: 200, headers: { get: (name: string) => (name.toLowerCase() === 'etag' ? '"h1"' : null) }, json: async () => fixture('history') };
    }) as Fetch,
  };
  return server;
}

test('a navigation to / asks for History at the page own parameters and arrives as the Ledger, held for the version it is of', async () => {
  const server = historyServer();
  const router = createRouter({ get: server.get });
  const arrived = await router.navigate('?before=abc&look=nord', '"h1"', '/');
  assert.deepEqual(server.urls, ['/api/v0/history?before=abc']);
  assert.equal(arrived?.path, '/');
  assert.deepEqual(arrived?.query.segments, ['before=abc', 'look=nord']);
  assert.equal(arrived?.list.kind === 'page' && arrived.list.etag, '"h1"');
  // The settings do not pick the rows, so a link differing in them is the page held; another `before` is another page.
  await router.navigate('?before=abc&theme=dark', '"h1"', '/');
  assert.equal(server.urls.length, 1);
  await router.navigate('?before=def', '"h1"', '/');
  await router.navigate('', '"h1"', '/');
  assert.deepEqual(server.urls.slice(1), ['/api/v0/history?before=def', '/api/v0/history']);
  // Once Live names another version of History the held page is not current.
  await router.navigate('', '"h2"', '/');
  assert.equal(server.urls.length, 4);
});
