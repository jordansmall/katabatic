// The facts of one Child, asked for from the API and decoded before anything draws them.

import { decodeChild, type Child } from '../meaning/child.ts';
import { DecodeError } from '../meaning/decode.ts';
import { BUILD_HEADER, realFetch, type Fetch } from './fetch.ts';
import type { Heard } from './feed.ts';

/** What the page was told: the Child (`etag`: its version as the server named it, `null` if it named none), or none it can draw. */
export type ChildAnswer =
  | { kind: 'page'; child: Child; etag: string | null }
  // `not-found`: no started Child has the id; `unreadable`: it answered in a shape this page does not know; `failed`: it did not answer.
  | { kind: 'refused'; why: 'not-found' | 'unreadable' | 'failed' };

export type ChildReply = ChildAnswer | { kind: 'same' };

export function loadChild(id: string, etag?: undefined, get?: Fetch): Promise<Heard<ChildAnswer>>;
export function loadChild(id: string, etag?: string, get?: Fetch): Promise<Heard<ChildReply>>;
export async function loadChild(id: string, etag?: string, get: Fetch = realFetch): Promise<Heard<ChildReply>> {
  let response;
  try {
    response = await get(`/api/v0/children/${encodeURIComponent(id)}`, etag === undefined ? undefined : { headers: { 'If-None-Match': etag } });
  } catch {
    return { kind: 'refused', why: 'failed', build: null };
  }
  const build = response.headers.get(BUILD_HEADER);
  if (response.status === 304 && etag !== undefined) return { kind: 'same', build };
  if (response.status === 404) return { kind: 'refused', why: 'not-found', build };
  if (response.status !== 200) return { kind: 'refused', why: 'failed', build };
  try {
    return { kind: 'page', child: decodeChild(await response.json()), etag: response.headers.get('ETag'), build };
  } catch (error) {
    if (error instanceof DecodeError || error instanceof SyntaxError) return { kind: 'refused', why: 'unreadable', build };
    return { kind: 'refused', why: 'failed', build };
  }
}

/** `null` when the page carries none, or any this build does not understand: it is then asked for. */
export function readChild(text: string | null, etag: string | null): ChildAnswer | null {
  if (text === null) return null;
  try {
    return { kind: 'page', child: decodeChild(JSON.parse(text)), etag };
  } catch {
    return null;
  }
}
