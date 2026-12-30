// The Projects page's actions, asked of the Dashboard's API: the POST that writes a Request or changes a pause,
// and the following of a Request until Katabatic answers it. Nothing here knows Preact.

import {
  decodeAccepted,
  decodeActionFailure,
  decodeProjectState,
  decodeRequestAnswer,
  type Accepted,
  type Failure,
  type PauseAction,
  type ProjectState,
  type RequestKind,
  type RequestStage,
} from '../meaning/actions.ts';
import { realFetch, type Fetch } from './fetch.ts';
import type { Timer } from './poller.ts';

/** What an action's POST came to: `written` is a 202 (a Request is on disk), `failed` is that nothing was written. */
export type Asked = { written: Accepted } | { failed: Failure };

const post = (url: string, token: string, body: unknown, get: Fetch) =>
  get(url, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Katabatic-Token': token },
    body: JSON.stringify(body),
  });

type Response = Awaited<ReturnType<Fetch>>;

// A proxy's page or a body of another shape still means the action did nothing; the status is the only word left.
async function failureOf(response: Response): Promise<Failure> {
  try {
    return decodeActionFailure(await response.json());
  } catch {
    return { failed: 'error', word: `http-${response.status}` };
  }
}

export async function askRequest(kind: RequestKind, target: string, token: string, get: Fetch = realFetch): Promise<Asked> {
  let response;
  try {
    // Abort names a Child by its id; the others name a Project.
    response = await post(`/api/v0/${kind}`, token, kind === 'abort' ? { child: target } : { project: target }, get);
  } catch {
    return { failed: { failed: 'network' } };
  }
  if (response.status !== 202) return { failed: await failureOf(response) };
  try {
    return { written: decodeAccepted(await response.json()) };
  } catch {
    // The Request may well be on disk, but without its id nothing can follow it.
    return { failed: { failed: 'error', word: 'unreadable-answer' } };
  }
}

/** What a pause or resume came to: `done` carries the pause the Project has now, so the page can show it at once. */
export type Changed = { done: ProjectState } | { failed: Failure };

export async function changePause(
  action: PauseAction,
  project: string,
  length: string | null,
  token: string,
  get: Fetch = realFetch,
): Promise<Changed> {
  const trimmed = action === 'pause' ? length?.trim() : undefined;
  const body = trimmed ? { project, length: trimmed } : { project };
  let response;
  try {
    response = await post(`/api/v0/${action}`, token, body, get);
  } catch {
    return { failed: { failed: 'network' } };
  }
  if (response.status !== 200) return { failed: await failureOf(response) };
  try {
    return { done: decodeProjectState(await response.json()) };
  } catch {
    return { failed: { failed: 'error', word: 'unreadable-answer' } };
  }
}

export type FollowDeps = {
  timer: Timer;
  /** Milliseconds, on any clock that does not go back. */
  now: () => number;
  get?: Fetch;
};

// The same period the poller asks at.
const FOLLOW_PERIOD_MS = 1000;

/**
 * Follows a Request Katabatic was asked to take up, and tells `onStage` once of how it ended: `taken-up`, `refused`, or
 * `stale` when `maxAgeSeconds` have gone by since it was written with no answer. It reports what the answer says and
 * nothing before it. The returned function stops the following, for when the page is left.
 */
export function followRequest(id: string, maxAgeSeconds: number, onStage: (stage: RequestStage) => void, deps: FollowDeps): () => void {
  const get = deps.get ?? realFetch;
  const deadline = deps.now() + maxAgeSeconds * 1000;
  let etag: string | null = null;
  let wait: unknown = null;
  let limit: unknown = null;
  let stopped = false;

  const disarm = (): void => {
    if (limit !== null) deps.timer.clear(limit);
    limit = null;
  };

  const finish = (stage: RequestStage): void => {
    stopped = true;
    disarm();
    onStage(stage);
  };

  async function ask(): Promise<void> {
    try {
      const response = await get(`/api/v0/requests/${encodeURIComponent(id)}`, etag === null ? undefined : { headers: { 'If-None-Match': etag } });
      if (stopped || response.status !== 200) return;
      const answer = decodeRequestAnswer(await response.json());
      if (stopped) return;
      if (answer.answer === 'accepted') return finish({ stage: 'taken-up' });
      if (answer.answer === 'refused') return finish({ stage: 'refused', reason: answer.reason });
      etag = response.headers.get('ETag');
    } catch {
      // No answer, or one this build cannot read: ask again, until the Request is stale.
    }
  }

  const schedule = (): void => {
    wait = deps.timer.set(async () => {
      wait = null;
      // A GET that never settles would otherwise keep the mark "written" forever. A poll that starts at the deadline
      // gets one more period, so an answer to the last poll can still win.
      limit = deps.timer.set(() => finish({ stage: 'stale' }), Math.max(deadline - deps.now(), FOLLOW_PERIOD_MS));
      await ask();
      disarm();
      if (stopped) return;
      if (deps.now() >= deadline) return finish({ stage: 'stale' });
      schedule();
    }, FOLLOW_PERIOD_MS);
  };
  schedule();

  return () => {
    stopped = true;
    if (wait !== null) deps.timer.clear(wait);
    wait = null;
    disarm();
  };
}
