// Moving between the pages the app draws itself, without a page load. Nothing here knows Preact.

import type { PageQuery } from '../meaning/query.ts';
import { parseQuery } from '../meaning/query.ts';
import { loadChild, type ChildAnswer } from './child.ts';
import { loadEvents, type FeedAnswer } from './feed.ts';
import { realFetch, type Fetch } from './fetch.ts';
import { historyUrl, loadHistory, type HistoryAnswer } from './history.ts';
import { loadProjects, type ProjectsAnswer } from './projects.ts';

/** The pages the app draws itself, and moves between without a page load. */
export type ChildPath = `/child/${string}`;
export type PagePath = '/' | '/events' | '/projects' | ChildPath;

/** The id a Child's address names, when it is one the server takes as plain (`markup::is_plain`). */
export const childId = (path: string): string | null => /^\/child\/([A-Za-z0-9._~:-]+)$/.exec(path)?.[1] ?? null;

/**
 * `ledger`: whether `/` is the app's Ledger. The server keeps its own Ledger there while it offers actions, so
 * a move to `/` is then a page load.
 */
export const pagePath = (path: string, ledger = false): PagePath | null =>
  path === '/' ? (ledger ? path : null) : path === '/events' || path === '/projects' ? path : childId(path) === null ? null : (path as ChildPath);

/**
 * The page and query string (with its `?`, or empty) of `href`, resolved against the document's `base`, when it is a
 * same-origin address of a page the app draws; else `null`. An address with a fragment is the browser's: it scrolls to it.
 */
export function movedPage(href: string, base: string, ledger = false): { path: PagePath; search: string } | null {
  let url;
  try {
    url = new URL(href, base);
  } catch {
    return null;
  }
  const path = pagePath(url.pathname, ledger);
  if (url.origin !== new URL(base).origin || path === null || url.hash !== '') return null;
  return { path, search: url.search };
}

/** A page that is ready to be shown whole: the page and query it is of, and the list answered to it. */
export type Arrival =
  | { path: '/'; query: PageQuery; list: HistoryAnswer }
  | { path: '/events'; query: PageQuery; list: FeedAnswer }
  | { path: '/projects'; query: PageQuery; list: ProjectsAnswer }
  | { path: ChildPath; query: PageQuery; list: ChildAnswer };

/** `keep`: how many pages are held at most. */
export type RouterDeps = { get?: Fetch; keep?: number };

type Answer = FeedAnswer | ProjectsAnswer | ChildAnswer | HistoryAnswer;

/** A page held, and the version it is current at: its own ETag for a list, the events' version a Child was asked at. */
type Held = { page: Answer & { kind: 'page' }; at: string | null };

export function createRouter(deps: RouterDeps = {}) {
  const get = deps.get ?? realFetch;
  const keep = deps.keep ?? 16;
  // Keyed by page and address: a list's version is of the State root and ignores the query, so it cannot tell pages apart.
  // The Projects resource has no query, and a Child's query only says which of its logs to show, so those pages are keyed by path alone.
  // History's rows are picked by its own parameters, not by the settings a link carries, so it is keyed by the address it is asked at.
  const keyOf = (path: PagePath, search: string): string =>
    path === '/events' ? path + search : path === '/' ? historyUrl(parseQuery(search)) : path;
  const pages = new Map<string, Held>();
  let latest = 0;

  const keepOne = (key: string, held: Held): void => {
    pages.delete(key);
    pages.set(key, held);
    for (const oldest of pages.keys()) {
      if (pages.size <= keep) break;
      pages.delete(oldest);
    }
  };

  const keepAnswer = (key: string, answer: Answer, at: string | null): void => {
    if (answer.kind === 'page') keepOne(key, { page: answer, at: at ?? answer.etag });
  };

  /** The page held at `key` if it is still current at the `version` the page now knows. */
  const held = (key: string, version: string | null): Answer | null => {
    const found = pages.get(key);
    if (found === undefined || version === null || found.at !== version) return null;
    // Last in the order is the most recently used.
    keepOne(key, found);
    return found.page;
  };

  const flights = new Map<string, Promise<Answer>>();

  /** One request per address at a time: whoever asks while it is in flight shares its answer. */
  const ask = (path: PagePath, search: string, version: string | null): Promise<Answer> => {
    const key = keyOf(path, search);
    const flying = flights.get(key);
    if (flying !== undefined) return flying;
    const id = childId(path);
    const asked =
      id !== null
        ? loadChild(id, undefined, get)
        : path === '/'
          ? loadHistory(parseQuery(search), undefined, get)
          : path === '/events'
            ? loadEvents(parseQuery(search), undefined, get)
            : loadProjects(undefined, get);
    const flight = asked.then((answer) => {
      flights.delete(key);
      // A Child's ETag is its own, so what a Child is current at is the version the page knew when it asked.
      keepAnswer(key, answer, id === null ? null : version);
      return answer;
    });
    flights.set(key, flight);
    return flight;
  };

  return {
    /** Drops the navigation still waiting for its page, for the one that wanted it is now where it began. */
    cancel(): void {
      latest++;
    },
    /** Keeps the page at `search` as it is when it is left, so that coming back to it can be at once; `at` is the version it is current at, if not its own. */
    remember(search: string, list: Answer, path: PagePath = '/events', at: string | null = null): void {
      keepAnswer(keyOf(path, search), list, at);
    },
    /** Asks for the page at `search` ahead of a click, unless it is already held for the `version` the page knows. */
    prefetch(search: string, version: string | null, path: PagePath = '/events'): Promise<void> {
      if (held(keyOf(path, search), version) !== null) return Promise.resolve();
      return ask(path, search, version).then(() => undefined);
    },
    /** Asks for the page at `search`; settles `null` when a later navigation began before this one was answered. */
    async navigate(search: string, version: string | null, path: PagePath = '/events'): Promise<Arrival | null> {
      const mine = ++latest;
      const query = parseQuery(search);
      const list = held(keyOf(path, search), version) ?? (await ask(path, search, version));
      if (mine !== latest) return null;
      // `ask` answers each path with its own kind of list.
      if (path === '/') return { path, query, list: list as HistoryAnswer };
      if (path === '/events') return { path, query, list: list as FeedAnswer };
      if (path === '/projects') return { path, query, list: list as ProjectsAnswer };
      return { path, query, list: list as ChildAnswer };
    },
  };
}
