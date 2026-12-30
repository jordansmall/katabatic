// What the page says at a moment: the poller's snapshot and the clock, as plain values to draw.

import type { Snapshot } from './data/poller.ts';
import {
  eventsLoading,
  eventsRefused,
  eventsUnavailable,
  notCurrent,
  pageHeader,
  projectsLoading,
  projectsNotShown,
  updated,
  type Explanation,
  type InForce,
  type PageHeader,
} from './meaning/chrome.ts';
import { eventsView, type EventsView } from './meaning/events-page.ts';
import { projectsView, type ProjectsView } from './meaning/projects.ts';
import type { PageQuery } from './meaning/query.ts';

/** What the main draws: the feed once it has come, otherwise a sentence in its place. */
export type Feed =
  | { kind: 'sentence'; text: string }
  | { kind: 'explanation'; explanation: Explanation }
  | { kind: 'feed'; view: EventsView };

/** What the Projects page's main draws: the cards once the Live view has come, otherwise a sentence in their place. */
export type ProjectsPage = { kind: 'sentence'; text: string } | { kind: 'view'; view: ProjectsView };

export type PageView = {
  header: PageHeader;
  feed: Feed;
  /** Only on the Projects page; `null` at any other address. */
  projects: ProjectsPage | null;
  current: boolean;
  /** Said beside the header's age when what is shown is not current; `null` when it is. */
  notice: string | null;
  /** Whether `notice` is the updated mark rather than the not-current one. */
  updated: boolean;
};

/**
 * `now` is epoch seconds; ages and day headings are worked out from it, so a later `now` is a later page.
 * `heard` is when the snapshot's Live view arrived: the status age in it is the server's as of then.
 * `at` is the path the page is served at; only `/events` is the Events page and `/projects` the Projects page.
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
  return {
    header: pageHeader(at, query, aged, now, undefined, at === '/events' ? 'events' : at === '/projects' ? 'projects' : null, inForce, defaultLook, live?.actions === true),
    feed,
    projects,
    current: snapshot.current,
    notice: snapshot.updated ? updated : snapshot.current ? null : notCurrent,
    updated: snapshot.updated,
  };
}
