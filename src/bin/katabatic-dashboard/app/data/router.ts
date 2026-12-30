// Moving between the pages the app draws itself, without a page load. Nothing here knows Preact.

import type { PageQuery } from '../meaning/query.ts';
import { parseQuery } from '../meaning/query.ts';
import { loadEvents, type FeedAnswer } from './feed.ts';
import { realFetch, type Fetch } from './fetch.ts';
import { loadProjects, type ProjectsAnswer } from './projects.ts';

/** The pages the app draws itself, and moves between without a page load. */
export type PagePath = '/events' | '/projects';

export const pagePath = (path: string): PagePath | null => (path === '/events' || path === '/projects' ? path : null);

/**
 * Whether the app draws `path` itself. With actions on the Projects page is the server's, whose forms the app's page
 * has not got yet, so it is only ever loaded whole.
 */
export const draws = (path: PagePath, actions: boolean): boolean => !(actions && path === '/projects');

/**
 * The page and query string (with its `?`, or empty) of `href`, resolved against the document's `base`, when it is a
 * same-origin address of a page the app draws; else `null`. An address with a fragment is the browser's: it scrolls to it.
 */
export function movedPage(href: string, base: string, actions = false): { path: PagePath; search: string } | null {
  let url;
  try {
    url = new URL(href, base);
  } catch {
    return null;
  }
  const path = pagePath(url.pathname);
  if (url.origin !== new URL(base).origin || path === null || url.hash !== '' || !draws(path, actions)) return null;
  return { path, search: url.search };
}

/** A page that is ready to be shown whole: the page and query it is of, and the list answered to it. */
export type Arrival =
  | { path: '/events'; query: PageQuery; list: FeedAnswer }
  | { path: '/projects'; query: PageQuery; list: ProjectsAnswer };

/** `keep`: how many pages are held at most. */
export type RouterDeps = { get?: Fetch; keep?: number };

type Held = (FeedAnswer | ProjectsAnswer) & { kind: 'page' };

export function createRouter(deps: RouterDeps = {}) {
  const get = deps.get ?? realFetch;
  const keep = deps.keep ?? 16;
  // Keyed by page and address: a list's version is of the State root and ignores the query, so it cannot tell pages apart.
  // The Projects resource has no query, so its pages are keyed by path alone.
  const keyOf = (path: PagePath, search: string): string => (path === '/projects' ? path : path + search);
  const pages = new Map<string, Held>();
  let latest = 0;

  const keepOne = (key: string, page: Held): void => {
    pages.delete(key);
    pages.set(key, page);
    for (const oldest of pages.keys()) {
      if (pages.size <= keep) break;
      pages.delete(oldest);
    }
  };

  /** The page held at `key` if its list is still the `version` it is of. */
  const held = (key: string, version: string | null): Held | null => {
    const page = pages.get(key);
    if (page === undefined || version === null || page.etag !== version) return null;
    // Last in the order is the most recently used.
    keepOne(key, page);
    return page;
  };

  const flights = new Map<string, Promise<FeedAnswer | ProjectsAnswer>>();

  /** One request per address at a time: whoever asks while it is in flight shares its answer. */
  const ask = (path: PagePath, search: string): Promise<FeedAnswer | ProjectsAnswer> => {
    const key = keyOf(path, search);
    const flying = flights.get(key);
    if (flying !== undefined) return flying;
    const asked = path === '/events' ? loadEvents(parseQuery(search), undefined, get) : loadProjects(undefined, get);
    const flight = asked.then((list) => {
      flights.delete(key);
      if (list.kind === 'page') keepOne(key, list);
      return list;
    });
    flights.set(key, flight);
    return flight;
  };

  return {
    /** Drops the navigation still waiting for its page, for the one that wanted it is now where it began. */
    cancel(): void {
      latest++;
    },
    /** Keeps the page at `search` as it is when it is left, so that coming back to it can be at once. */
    remember(search: string, list: FeedAnswer | ProjectsAnswer, path: PagePath = '/events'): void {
      if (list.kind === 'page') keepOne(keyOf(path, search), list);
    },
    /** Asks for the page at `search` ahead of a click, unless it is already held for the list's `version`. */
    prefetch(search: string, version: string | null, path: PagePath = '/events'): Promise<void> {
      if (held(keyOf(path, search), version) !== null) return Promise.resolve();
      return ask(path, search).then(() => undefined);
    },
    /** Asks for the page at `search`; settles `null` when a later navigation began before this one was answered. */
    async navigate(search: string, version: string | null, path: PagePath = '/events'): Promise<Arrival | null> {
      const mine = ++latest;
      const query = parseQuery(search);
      const list = held(keyOf(path, search), version) ?? (await ask(path, search));
      if (mine !== latest) return null;
      // `ask` answers each path with its own kind of list.
      return path === '/events' ? { path, query, list: list as FeedAnswer } : { path, query, list: list as ProjectsAnswer };
    },
  };
}
