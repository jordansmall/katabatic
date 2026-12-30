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
  const arriving = router.navigate('?project=demo');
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
  const first = router.navigate('?project=a');
  const second = router.navigate('?project=b');
  // The first is answered last, as a slow answer is.
  server.release[1]!();
  assert.deepEqual((await second)?.query.segments, ['project=b']);
  server.release[0]!();
  assert.equal(await first, null);
});
