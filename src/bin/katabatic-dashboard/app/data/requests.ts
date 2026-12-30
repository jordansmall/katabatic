// What each Project's check now or try again, and each Child's abort, has come to, held outside the cards so it
// outlives their redraws. Nothing here knows Preact.

import { requestMark, type RequestKind, type RequestStage } from '../meaning/actions.ts';
import { askRequest, followRequest } from './actions.ts';
import { realFetch, type Fetch } from './fetch.ts';
import type { Timer } from './poller.ts';

export type Pending = { kind: RequestKind; stage: RequestStage };

export type RequestsDeps = {
  token: string;
  timer: Timer;
  /** Milliseconds, on any clock that does not go back. */
  now: () => number;
  get?: Fetch;
  /** Called whenever a stage changes. */
  changed: () => void;
};

export function createRequests(deps: RequestsDeps) {
  const get = deps.get ?? realFetch;
  // An abort is about a Child and the rest about a Project, so a Child's id and a Project's name never share a key.
  const stages = new Map<string, Pending>();
  const aborts = new Map<string, Pending>();
  const followers = new Map<string, () => void>();
  // A POST still out when the page is left must not draw a mark on whatever page is then on show.
  let visit = 0;

  return {
    /** The latest stage of each Project's Request, by Project name. */
    stages: (): ReadonlyMap<string, Pending> => stages,
    /** The latest stage of each Child's abort, by Child id. */
    aborts: (): ReadonlyMap<string, Pending> => aborts,
    /** Asks for `kind` of `target` (a Child's id for abort, else a Project's name) unless an earlier Request of it is still waiting on Katabatic. */
    async ask(kind: RequestKind, target: string): Promise<void> {
      const held = kind === 'abort' ? aborts : stages;
      const key = `${kind === 'abort' ? 'abort' : 'project'}:${target}`;
      const set = (pending: Pending): void => {
        held.set(target, pending);
        deps.changed();
      };
      const earlier = held.get(target);
      if (earlier !== undefined && requestMark(earlier.kind, target, earlier.stage).busy) return;
      const mine = visit;
      set({ kind, stage: { stage: 'asked' } });
      const asked = await askRequest(kind, target, deps.token, get);
      if (mine !== visit) return;
      if ('failed' in asked) return set({ kind, stage: { stage: 'failed', failure: asked.failed } });
      // `followRequest` never reports `written`: it is this page that knows the Request is on disk.
      set({ kind, stage: { stage: 'written' } });
      followers.set(
        key,
        followRequest(
          asked.written.id,
          asked.written.maxAge,
          (stage) => {
            followers.delete(key);
            set({ kind, stage });
          },
          { timer: deps.timer, now: deps.now, get },
        ),
      );
    },
    /** For when the page is left: stops following every Request and forgets what they had come to. */
    leave(): void {
      visit++;
      for (const stop of followers.values()) stop();
      followers.clear();
      stages.clear();
      aborts.clear();
    },
  };
}
