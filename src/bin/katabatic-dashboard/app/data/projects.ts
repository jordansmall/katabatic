// The facts the Projects page needs beyond the Live view, asked for from the API and decoded before anything draws them.

import { DecodeError } from '../meaning/decode.ts';
import { decodeProjects, type Projects } from '../meaning/projects.ts';
import { BUILD_HEADER, realFetch, type Fetch } from './fetch.ts';
import type { Heard } from './feed.ts';

/** What the page was told: the facts (`etag`: their version as the server named it, `null` if it named none), or none it can draw. */
export type ProjectsAnswer =
  | { kind: 'page'; more: Projects; etag: string | null }
  // `unreadable`: it answered in a shape this page does not know; `failed`: it did not answer.
  | { kind: 'refused'; why: 'unreadable' | 'failed' };

export type ProjectsReply = ProjectsAnswer | { kind: 'same' };

export function loadProjects(etag?: undefined, get?: Fetch): Promise<Heard<ProjectsAnswer>>;
export function loadProjects(etag?: string, get?: Fetch): Promise<Heard<ProjectsReply>>;
export async function loadProjects(etag?: string, get: Fetch = realFetch): Promise<Heard<ProjectsReply>> {
  let response;
  try {
    response = await get('/api/v0/projects', etag === undefined ? undefined : { headers: { 'If-None-Match': etag } });
  } catch {
    return { kind: 'refused', why: 'failed', build: null };
  }
  const build = response.headers.get(BUILD_HEADER);
  if (response.status === 304 && etag !== undefined) return { kind: 'same', build };
  if (response.status !== 200) return { kind: 'refused', why: 'failed', build };
  try {
    return { kind: 'page', more: decodeProjects(await response.json()), etag: response.headers.get('ETag'), build };
  } catch (error) {
    if (error instanceof DecodeError || error instanceof SyntaxError) return { kind: 'refused', why: 'unreadable', build };
    return { kind: 'refused', why: 'failed', build };
  }
}

/** `null` when the page carries none, or any this build does not understand: they are then asked for. */
export function readProjects(text: string | null, etag: string | null): ProjectsAnswer | null {
  if (text === null) return null;
  try {
    return { kind: 'page', more: decodeProjects(JSON.parse(text)), etag };
  } catch {
    return null;
  }
}
