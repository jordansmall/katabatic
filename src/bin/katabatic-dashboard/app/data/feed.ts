// The page's own list, asked for from the API and decoded before anything draws it.

import { DecodeError } from '../meaning/decode.ts';
import { decodeEventsPage, type EventsPage } from '../meaning/events.ts';
import { decodeNotAvailable, type UnavailableCase } from '../meaning/live.ts';
import type { PageQuery } from '../meaning/query.ts';
import { realFetch, type Fetch } from './fetch.ts';

export type { Fetch };

/** What the page was told: an answer, the Events database's own refusal, or none it can draw. */
export type FeedAnswer =
  // `etag`: the version of the list as the server named it, `null` when it named none.
  | { kind: 'page'; page: EventsPage; etag: string | null }
  | { kind: 'unavailable'; why: UnavailableCase }
  // `unreadable`: it answered in a shape this page does not know; `failed`: it did not answer.
  | { kind: 'refused'; why: 'unreadable' | 'failed' };

/** What a conditional ask is answered with: also that the list is still the version it named. */
export type FeedReply = FeedAnswer | { kind: 'same' };

// The page's own parameters; the settings (look, theme, live) and `tz` are not the feed's.
const OWN = ['project', 'kind', 'routine', 'before', 'size'];

/** The feed's address with the page's own segments as received, never decoded or re-encoded. */
export function feedUrl(query: PageQuery): string {
  const own = query.segments.filter((segment) => OWN.includes(segment.split('=')[0] ?? ''));
  return `/api/v0/events${own.length === 0 ? '' : `?${own.join('&')}`}`;
}

export function loadEvents(query: PageQuery, etag?: undefined, get?: Fetch): Promise<FeedAnswer>;
export function loadEvents(query: PageQuery, etag?: string, get?: Fetch): Promise<FeedReply>;
export async function loadEvents(query: PageQuery, etag?: string, get: Fetch = realFetch): Promise<FeedReply> {
  let response;
  try {
    response = await get(feedUrl(query), etag === undefined ? undefined : { headers: { 'If-None-Match': etag } });
  } catch {
    return { kind: 'refused', why: 'failed' };
  }
  if (response.status === 304 && etag !== undefined) return { kind: 'same' };
  if (response.status !== 200 && response.status !== 503) return { kind: 'refused', why: 'failed' };
  try {
    const body = await response.json();
    return response.status === 503
      ? { kind: 'unavailable', why: decodeNotAvailable(body).unavailable }
      : { kind: 'page', page: decodeEventsPage(body), etag: response.headers.get('ETag') };
  } catch (error) {
    if (error instanceof DecodeError || error instanceof SyntaxError) return { kind: 'refused', why: 'unreadable' };
    return { kind: 'refused', why: 'failed' };
  }
}
