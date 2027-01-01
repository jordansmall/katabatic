// The page's own list, asked for from the API and decoded before anything draws it.

import { DecodeError } from '../meaning/decode.ts';
import { decodeEventsPage, type EventsPage } from '../meaning/events.ts';
import { decodeNotAvailable, type UnavailableCase } from '../meaning/live.ts';
import type { PageQuery } from '../meaning/query.ts';
import { BUILD_HEADER, realFetch, type Fetch } from './fetch.ts';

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

/** An answer with the server build it names, `null` if it named none. */
export type Heard<T> = T & { build: string | null };

// The page's own parameters; the settings (look, theme, live) and `tz` are not the feed's.
const OWN = ['project', 'kind', 'routine', 'before', 'through', 'size'];

/** The feed's address with the page's own segments as received, never decoded or re-encoded. */
export function feedUrl(query: PageQuery): string {
  const own = query.segments.filter((segment) => OWN.includes(segment.split('=')[0] ?? ''));
  return `/api/v0/events${own.length === 0 ? '' : `?${own.join('&')}`}`;
}

export function loadEvents(query: PageQuery, etag?: undefined, get?: Fetch): Promise<Heard<FeedAnswer>>;
export function loadEvents(query: PageQuery, etag?: string, get?: Fetch): Promise<Heard<FeedReply>>;
export async function loadEvents(query: PageQuery, etag?: string, get: Fetch = realFetch): Promise<Heard<FeedReply>> {
  let response;
  try {
    response = await get(feedUrl(query), etag === undefined ? undefined : { headers: { 'If-None-Match': etag } });
  } catch {
    return { kind: 'refused', why: 'failed', build: null };
  }
  const build = response.headers.get(BUILD_HEADER);
  if (response.status === 304 && etag !== undefined) return { kind: 'same', build };
  if (response.status !== 200 && response.status !== 503) return { kind: 'refused', why: 'failed', build };
  try {
    const body = await response.json();
    return response.status === 503
      ? { kind: 'unavailable', why: decodeNotAvailable(body).unavailable, build }
      : { kind: 'page', page: decodeEventsPage(body), etag: response.headers.get('ETag'), build };
  } catch (error) {
    if (error instanceof DecodeError || error instanceof SyntaxError) return { kind: 'refused', why: 'unreadable', build };
    return { kind: 'refused', why: 'failed', build };
  }
}

/** `null` when the page carries no list, or one this build does not understand: the list is then asked for. */
export function readEvents(text: string | null, etag: string | null): FeedAnswer | null {
  if (text === null) return null;
  try {
    return { kind: 'page', page: decodeEventsPage(JSON.parse(text)), etag };
  } catch {
    return null;
  }
}
