// What the page says at a moment: the poller's snapshot and the clock, as plain values to draw.

import type { Snapshot } from './data/poller.ts';
import {
  eventsLoading,
  eventsRefused,
  eventsUnavailable,
  notCurrent,
  pageHeader,
  type Explanation,
  type InForce,
  type PageHeader,
} from './meaning/chrome.ts';
import { eventsView, type EventsView } from './meaning/events-page.ts';
import type { PageQuery } from './meaning/query.ts';

/** What the main draws: the feed once it has come, otherwise a sentence in its place. */
export type Feed =
  | { kind: 'sentence'; text: string }
  | { kind: 'explanation'; explanation: Explanation }
  | { kind: 'feed'; view: EventsView };

export type PageView = {
  header: PageHeader;
  feed: Feed;
  current: boolean;
  /** Said beside the header's age when what is shown is not current; `null` when it is. */
  notice: string | null;
};

/**
 * `now` is epoch seconds; ages and day headings are worked out from it, so a later `now` is a later page.
 * `heard` is when the snapshot's Live view arrived: the status age in it is the server's as of then.
 */
export function pageView(
  snapshot: Snapshot,
  query: PageQuery,
  now: number,
  heard: number,
  inForce: InForce,
  defaultLook: string,
): PageView {
  const { list, live } = snapshot;
  const status = live?.status ?? null;
  const aged =
    status !== null && 'age' in status && status.age !== null
      ? { ...status, age: status.age + Math.max(0, now - heard) }
      : status;
  const feed: Feed =
    list === null
      ? { kind: 'sentence', text: eventsLoading }
      : list.kind === 'page'
        ? { kind: 'feed', view: eventsView(list.page, query, now) }
        : list.kind === 'unavailable'
          ? { kind: 'explanation', explanation: eventsUnavailable(list.why) }
          : { kind: 'sentence', text: eventsRefused(list.why) };
  return {
    header: pageHeader('/events', query, aged, now, undefined, 'events', inForce, defaultLook),
    feed,
    current: snapshot.current,
    notice: snapshot.current ? null : notCurrent,
  };
}
