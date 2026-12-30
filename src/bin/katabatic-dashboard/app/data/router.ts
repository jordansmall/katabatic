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

export type RouterDeps = { get?: Fetch };

export function createRouter(deps: RouterDeps = {}) {
  const get = deps.get ?? realFetch;
  let latest = 0;

  return {
    /** Asks for the page at `search`; settles `null` when a later navigation began before this one was answered. */
    async navigate(search: string): Promise<Arrival | null> {
      const mine = ++latest;
      const query = parseQuery(search);
      const list = await loadEvents(query, undefined, get);
      return mine === latest ? { query, list } : null;
    },
  };
}
