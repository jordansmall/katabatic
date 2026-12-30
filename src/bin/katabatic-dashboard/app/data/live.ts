// The Live view the server inlined in the page, and the one it answers when asked, decoded as the API's own answer is.

import { DecodeError } from '../meaning/decode.ts';
import { decodeLive, type Live } from '../meaning/live.ts';
import { BUILD_HEADER, realFetch, type Fetch } from './fetch.ts';

/** `null` when the page carries none, or one this build does not understand: the header then leaves its age out. */
export function readLive(text: string | null): Live | null {
  if (text === null) return null;
  try {
    return decodeLive(JSON.parse(text));
  } catch {
    return null;
  }
}

/**
 * `same`: the server holds the version asked about. `unreadable`: it answered in a shape this build cannot read.
 * `failed`: no answer, or not the kind it gives. `build`: the server build the answer names, `null` if none.
 */
export type LiveAnswer = (
  | { kind: 'live'; live: Live; etag: string | null }
  | { kind: 'same' }
  | { kind: 'unreadable' }
  | { kind: 'failed' }
) & { build: string | null };

export async function loadLive(etag?: string, get: Fetch = realFetch): Promise<LiveAnswer> {
  let response;
  try {
    response = await get('/api/v0/live', etag === undefined ? undefined : { headers: { 'If-None-Match': etag } });
  } catch {
    return { kind: 'failed', build: null };
  }
  const build = response.headers.get(BUILD_HEADER);
  if (response.status === 304 && etag !== undefined) return { kind: 'same', build };
  if (response.status !== 200) return { kind: 'failed', build };
  try {
    return { kind: 'live', live: decodeLive(await response.json()), etag: response.headers.get('ETag'), build };
  } catch (error) {
    return error instanceof DecodeError || error instanceof SyntaxError ? { kind: 'unreadable', build } : { kind: 'failed', build };
  }
}
