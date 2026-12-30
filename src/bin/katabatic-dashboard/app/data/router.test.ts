import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import type { Fetch } from './fetch.ts';
import { createRouter, movedSearch } from './router.ts';

const fixture = (name: string): any =>
  JSON.parse(readFileSync(new URL(`../../../../../tests/fixtures/dashboard-api/${name}.json`, import.meta.url), 'utf8'));

test('only a same-origin /events address is one the page moves to itself', () => {
  const origin = 'http://dash.test';
  assert.equal(movedSearch('/events?project=demo', origin), '?project=demo');
  assert.equal(movedSearch('/events', origin), '');
  assert.equal(movedSearch('http://dash.test/events?size=2', origin), '?size=2');
  assert.equal(movedSearch('http://other.test/events', origin), null);
  assert.equal(movedSearch('/', origin), null);
  assert.equal(movedSearch('/projects', origin), null);
  assert.equal(movedSearch('/events/more', origin), null);
  assert.equal(movedSearch('/events?size=2#top', origin), null);
  assert.equal(movedSearch('#top', origin), null);
});

test('a relative address is resolved against the document, as the browser follows it', () => {
  const base = 'http://dash.test/events?project=demo';
  assert.equal(movedSearch('?size=2', base), '?size=2');
  assert.equal(movedSearch('events?size=2', base), '?size=2');
  assert.equal(movedSearch('?size=2', 'http://dash.test/projects'), null);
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
