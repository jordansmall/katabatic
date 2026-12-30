// The Live view the server inlined in the page, and the one it answers when asked, decoded as the API's own answer is.

import { decodeLive, type Live } from '../meaning/live.ts';
import { realFetch, type Fetch } from './fetch.ts';

/** `null` when the page carries none, or one this build does not understand: the header then leaves its age out. */
export function readLive(text: string | null): Live | null {
  if (text === null) return null;
  try {
    return decodeLive(JSON.parse(text));
  } catch {
    return null;
  }
}

/** `same`: the server holds the version asked about. `failed`: no answer, or none this build can read. */
export type LiveAnswer = { kind: 'live'; live: Live; etag: string | null } | { kind: 'same' } | { kind: 'failed' };

export async function loadLive(etag?: string, get: Fetch = realFetch): Promise<LiveAnswer> {
  try {
    const response = await get('/api/v0/live', etag === undefined ? undefined : { headers: { 'If-None-Match': etag } });
    if (response.status === 304 && etag !== undefined) return { kind: 'same' };
    if (response.status !== 200) return { kind: 'failed' };
    return { kind: 'live', live: decodeLive(await response.json()), etag: response.headers.get('ETag') };
  } catch {
    return { kind: 'failed' };
  }
}
