// History, asked for from the API and decoded before anything draws it.

import { DecodeError } from '../meaning/decode.ts';
import { decodeHistory, type History } from '../meaning/history.ts';
import { decodeNotAvailable, type UnavailableCase } from '../meaning/live.ts';
import type { PageQuery } from '../meaning/query.ts';
import type { Heard } from './feed.ts';
import { BUILD_HEADER, realFetch, type Fetch } from './fetch.ts';

/** What the page was told: an answer, the Events database's own refusal, or none it can draw. */
export type HistoryAnswer =
  // `etag`: the version of History as the server named it, `null` when it named none.
  | { kind: 'page'; page: History; etag: string | null }
  | { kind: 'unavailable'; why: UnavailableCase }
  // `unreadable`: it answered in a shape this page does not know; `failed`: it did not answer.
  | { kind: 'refused'; why: 'unreadable' | 'failed' };

/** What a conditional ask is answered with: also that History is still the version it named. */
export type HistoryReply = HistoryAnswer | { kind: 'same' };

// The page's own parameters; the settings (look, theme, live) and `tz` are not History's.
const OWN = ['project', 'failed', 'before', 'through', 'size'];

/** History's address with the page's own segments as received, never decoded or re-encoded. */
export function historyUrl(query: PageQuery): string {
  const own = query.segments.filter((segment) => OWN.includes(segment.split('=')[0] ?? ''));
  return `/api/v0/history${own.length === 0 ? '' : `?${own.join('&')}`}`;
}

export function loadHistory(query: PageQuery, etag?: undefined, get?: Fetch): Promise<Heard<HistoryAnswer>>;
export function loadHistory(query: PageQuery, etag?: string, get?: Fetch): Promise<Heard<HistoryReply>>;
export async function loadHistory(query: PageQuery, etag?: string, get: Fetch = realFetch): Promise<Heard<HistoryReply>> {
  let response;
  try {
    response = await get(historyUrl(query), etag === undefined ? undefined : { headers: { 'If-None-Match': etag } });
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
      : { kind: 'page', page: decodeHistory(body), etag: response.headers.get('ETag'), build };
  } catch (error) {
    if (error instanceof DecodeError || error instanceof SyntaxError) return { kind: 'refused', why: 'unreadable', build };
    return { kind: 'refused', why: 'failed', build };
  }
}

/** `null` when the page carries no History, or one this build does not understand: it is then asked for. */
export function readHistory(text: string | null, etag: string | null): HistoryAnswer | null {
  if (text === null) return null;
  try {
    return { kind: 'page', page: decodeHistory(JSON.parse(text)), etag };
  } catch {
    return null;
  }
}
