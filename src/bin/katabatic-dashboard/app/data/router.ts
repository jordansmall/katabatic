// Moving between the pages the app draws itself, without a page load. Nothing here knows Preact.

import type { PageQuery } from '../meaning/query.ts';
import { parseQuery } from '../meaning/query.ts';
import { loadEvents, type FeedAnswer } from './feed.ts';
import { realFetch, type Fetch } from './fetch.ts';

/** The query string (with its `?`, or empty) of `href`, resolved against the document's `base`, when it is a same-origin address of the Events page; else `null`. */
export function movedSearch(href: string, base: string): string | null {
  let url;
  try {
    url = new URL(href, base);
  } catch {
    return null;
  }
  if (url.origin !== new URL(base).origin || url.pathname !== '/events' || url.hash !== '') return null;
  return url.search;
}

/** A page that is ready to be shown whole: the query it is of and the list answered to it. */
export type Arrival = { query: PageQuery; list: FeedAnswer };

/** `keep`: how many pages are held at most. */
export type RouterDeps = { get?: Fetch; keep?: number };

export function createRouter(deps: RouterDeps = {}) {
  const get = deps.get ?? realFetch;
  const keep = deps.keep ?? 16;
  // Keyed by address: the list's version is of the State root and ignores the query, so it cannot tell pages apart.
  const pages = new Map<string, FeedAnswer & { kind: 'page' }>();
  let latest = 0;

  const keepOne = (search: string, page: FeedAnswer & { kind: 'page' }): void => {
    pages.delete(search);
    pages.set(search, page);
    for (const oldest of pages.keys()) {
      if (pages.size <= keep) break;
      pages.delete(oldest);
    }
  };

  /** The page held for `search` if the list is still the `version` it is of. */
  const held = (search: string, version: string | null): FeedAnswer | null => {
    const page = pages.get(search);
    if (page === undefined || version === null || page.etag !== version) return null;
    // Last in the order is the most recently used.
    keepOne(search, page);
    return page;
  };

  const flights = new Map<string, Promise<FeedAnswer>>();

  /** One request per address at a time: whoever asks while it is in flight shares its answer. */
  const ask = (search: string): Promise<FeedAnswer> => {
    const flying = flights.get(search);
    if (flying !== undefined) return flying;
    const flight = loadEvents(parseQuery(search), undefined, get).then((list) => {
      flights.delete(search);
      if (list.kind === 'page') keepOne(search, list);
      return list;
    });
    flights.set(search, flight);
    return flight;
  };

  return {
    /** Drops the navigation still waiting for its page, for the one that wanted it is now where it began. */
    cancel(): void {
      latest++;
    },
    /** Keeps the page at `search` as it is when it is left, so that coming back to it can be at once. */
    remember(search: string, list: FeedAnswer): void {
      if (list.kind === 'page') keepOne(search, list);
    },
    /** Asks for the page at `search` ahead of a click, unless it is already held for the list's `version`. */
    prefetch(search: string, version: string | null): Promise<void> {
      if (held(search, version) !== null) return Promise.resolve();
      return ask(search).then(() => undefined);
    },
    /** Asks for the page at `search`; settles `null` when a later navigation began before this one was answered. */
    async navigate(search: string, version: string | null): Promise<Arrival | null> {
      const mine = ++latest;
      const query = parseQuery(search);
      const list = held(search, version) ?? (await ask(search));
      return mine === latest ? { query, list } : null;
    },
  };
}
