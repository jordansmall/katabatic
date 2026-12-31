// What the page says at a moment: the poller's snapshot and the clock, as plain values to draw.

import type { Snapshot } from './data/poller.ts';
import { childId } from './data/router.ts';
import {
  childLoading,
  childRefused,
  eventsLoading,
  eventsRefused,
  eventsUnavailable,
  historyLoading,
  historyRefused,
  ledgerLoading,
  ledgerNotShown,
  noSuchPage,
  notCurrent,
  pageHeader,
  projectsLoading,
  projectsNotShown,
  updated,
  type Explanation,
  type InForce,
  type PageHeader,
} from './meaning/chrome.ts';
import { childView, ledgerLogsView, type ChildLogs, type ChildView } from './meaning/child.ts';
import { eventsView, type EventsView } from './meaning/events-page.ts';
import { historyView, type HistoryView } from './meaning/history.ts';
import { ledgerView, openedChild, type LedgerView } from './meaning/ledger.ts';
import { projectsView, type ProjectsView } from './meaning/projects.ts';
import type { PageQuery } from './meaning/query.ts';

/** What the main draws: the feed once it has come, otherwise a sentence in its place. */
export type Feed =
  | { kind: 'sentence'; text: string }
  | { kind: 'explanation'; explanation: Explanation }
  | { kind: 'feed'; view: EventsView };

/** What the Projects page's main draws: the cards once the Live view has come, otherwise a sentence in their place. */
export type ProjectsPage = { kind: 'sentence'; text: string } | { kind: 'view'; view: ProjectsView };

/** What the Child page's main draws: the Child once it has come, a sentence in its place, or the word that there is no such Child. */
export type ChildPage = { kind: 'sentence'; text: string } | { kind: 'view'; view: ChildView } | { kind: 'missing' };

/** What the Ledger's two parts draw: each its view once it has come, otherwise a sentence (or, for History, an explanation) in its place. */
export type LedgerPage = {
  ledger: { kind: 'sentence'; text: string } | { kind: 'view'; view: LedgerView };
  history: { kind: 'sentence'; text: string } | { kind: 'explanation'; explanation: Explanation } | { kind: 'view'; view: HistoryView };
  /** The logs of the Child `open` names, once it has come; `null` when none is open, or it is not plain, unknown or not yet answered. */
  open: ChildLogs | null;
};

export type PageView = {
  header: PageHeader;
  feed: Feed;
  /** Only on the Projects page; `null` at any other address. */
  projects: ProjectsPage | null;
  /** Only on a Child's page; `null` at any other address. */
  child: ChildPage | null;
  /** Only on the Ledger, at `/`; `null` at any other address. */
  ledger: LedgerPage | null;
  /** The page's title, as the server titles it. */
  title: string;
  current: boolean;
  /** Said beside the header's age when what is shown is not current; `null` when it is. */
  notice: string | null;
  /** Whether `notice` is the updated mark rather than the not-current one. */
  updated: boolean;
};

/**
 * `now` is epoch seconds; ages and day headings are worked out from it, so a later `now` is a later page.
 * `heard` is when the snapshot's Live view arrived: the status age in it is the server's as of then.
 * `at` is the path the page is served at; only `/events` is the Events page, `/projects` the Projects page and `/` the Ledger.
 * The nav's link to the Ledger is the app's own, with no look or theme to carry.
 */
export function pageView(
  snapshot: Snapshot,
  query: PageQuery,
  now: number,
  heard: number,
  inForce: InForce,
  defaultLook: string,
  at = '/events',
): PageView {
  const { list, live } = snapshot;
  const status = live?.status ?? null;
  const aged =
    status !== null && 'age' in status && status.age !== null
      ? { ...status, age: status.age + Math.max(0, now - heard) }
      : status;
  const feed: Feed =
    list === null
      ? // An updated page asks for nothing more, so a list it never got would stay "loading" for good.
        { kind: 'sentence', text: snapshot.updated ? eventsRefused('unreadable') : eventsLoading }
      : list.kind === 'page'
        ? { kind: 'feed', view: eventsView(list.page, query, now) }
        : list.kind === 'unavailable'
          ? { kind: 'explanation', explanation: eventsUnavailable(list.why) }
          : { kind: 'sentence', text: eventsRefused(list.why) };
  // Without the facts Live leaves out the cards still draw, only without those; a page that asked for them says so when they fail.
  const more = snapshot.projects?.kind === 'page' ? snapshot.projects.more : { projects: [], unread: null };
  const projects: ProjectsPage | null =
    at !== '/projects'
      ? null
      : live === null
        ? { kind: 'sentence', text: snapshot.updated ? projectsNotShown : projectsLoading }
        : { kind: 'view', view: projectsView(live, more, query, now) };
  const opened = openedChild(query);
  const board = at !== '/' || live === null ? null : ledgerView(live, query, now);
  const onCard = board?.status.kind === 'status' && board.status.running.cards.some((card) => card.log?.shown === true);
  const ledger: LedgerPage | null =
    at !== '/'
      ? null
      : {
          open: opened !== null && snapshot.child?.kind === 'page' && snapshot.child.child.id === opened ? ledgerLogsView(snapshot.child.child, query) : null,
          ledger: board === null ? { kind: 'sentence', text: snapshot.updated ? ledgerNotShown : ledgerLoading } : { kind: 'view', view: board },
          history:
            snapshot.history === null
              ? { kind: 'sentence', text: snapshot.updated ? historyRefused('unreadable') : historyLoading }
              : snapshot.history.kind === 'page'
                ? { kind: 'view', view: historyView(snapshot.history.page, query, now, undefined, onCard) }
                : snapshot.history.kind === 'unavailable'
                  ? { kind: 'explanation', explanation: eventsUnavailable(snapshot.history.why) }
                  : { kind: 'sentence', text: historyRefused(snapshot.history.why) },
        };
  const id = childId(at);
  const shown = snapshot.child;
  const child: ChildPage | null =
    id === null
      ? null
      : shown === null
        ? { kind: 'sentence', text: snapshot.updated ? childRefused('unreadable') : childLoading }
        : shown.kind === 'page'
          ? { kind: 'view', view: childView(shown.child, query, now) }
          : shown.why === 'not-found'
            ? { kind: 'missing' }
            : { kind: 'sentence', text: childRefused(shown.why) };
  return {
    header: pageHeader(
      at,
      query,
      aged,
      now,
      undefined,
      at === '/' ? 'ledger' : at === '/events' ? 'events' : at === '/projects' ? 'projects' : null,
      inForce,
      defaultLook,
    ),
    feed,
    projects,
    child,
    ledger,
    title: child?.kind === 'view' ? child.view.title : child?.kind === 'missing' ? noSuchPage(at).heading : id !== null ? 'Child' : at === '/projects' ? 'Projects' : at === '/' ? 'Katabatic' : 'Events',
    current: snapshot.current,
    notice: snapshot.updated ? updated : snapshot.current ? null : notCurrent,
    updated: snapshot.updated,
  };
}
