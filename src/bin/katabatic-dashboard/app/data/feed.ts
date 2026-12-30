// The page's own list, asked for from the API and decoded before anything draws it.

import { DecodeError } from '../meaning/decode.ts';
import { decodeEventsPage, type EventsPage } from '../meaning/events.ts';
import { decodeNotAvailable, type UnavailableCase } from '../meaning/live.ts';
import type { PageQuery } from '../meaning/query.ts';

/** What the page was told: an answer, the Events database's own refusal, or none it can draw. */
export type FeedAnswer =
  | { kind: 'page'; page: EventsPage }
  | { kind: 'unavailable'; why: UnavailableCase }
  // `unreadable`: it answered in a shape this page does not know; `failed`: it did not answer.
  | { kind: 'refused'; why: 'unreadable' | 'failed' };

/** The part of `fetch` this reads, so a test can stand in for the network. */
export type Fetch = (url: string) => Promise<{ status: number; json(): Promise<unknown> }>;

// The page's own parameters; the settings (look, theme, live) and `tz` are not the feed's.
const OWN = ['project', 'kind', 'routine', 'before', 'size'];

/** The feed's address with the page's own segments as received, never decoded or re-encoded. */
export function feedUrl(query: PageQuery): string {
  const own = query.segments.filter((segment) => OWN.includes(segment.split('=')[0] ?? ''));
  return `/api/v0/events${own.length === 0 ? '' : `?${own.join('&')}`}`;
}

export async function loadEvents(query: PageQuery, get: Fetch = (url) => fetch(url)): Promise<FeedAnswer> {
  let response;
  try {
    response = await get(feedUrl(query));
  } catch {
    return { kind: 'refused', why: 'failed' };
  }
  if (response.status !== 200 && response.status !== 503) return { kind: 'refused', why: 'failed' };
  try {
    const body = await response.json();
    return response.status === 503
      ? { kind: 'unavailable', why: decodeNotAvailable(body).unavailable }
      : { kind: 'page', page: decodeEventsPage(body) };
  } catch (error) {
    if (error instanceof DecodeError || error instanceof SyntaxError) return { kind: 'refused', why: 'unreadable' };
    return { kind: 'refused', why: 'failed' };
  }
}
