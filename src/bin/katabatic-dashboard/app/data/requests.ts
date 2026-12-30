// What each Project's check now or try again has come to, held outside the cards so it outlives their redraws. Nothing
// here knows Preact.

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
  /** Called whenever a Project's stage changes. */
  changed: () => void;
};

export function createRequests(deps: RequestsDeps) {
  const get = deps.get ?? realFetch;
  const stages = new Map<string, Pending>();
  const followers = new Map<string, () => void>();
  // A POST still out when the page is left must not draw a mark on whatever page is then on show.
  let visit = 0;

  const set = (project: string, pending: Pending): void => {
    stages.set(project, pending);
    deps.changed();
  };

  return {
    /** The latest stage of each Project's Request, by Project name. */
    stages: (): ReadonlyMap<string, Pending> => stages,
    /** Asks for `kind` of `project` unless an earlier Request of it is still waiting on Katabatic. */
    async ask(kind: RequestKind, project: string): Promise<void> {
      const earlier = stages.get(project);
      if (earlier !== undefined && requestMark(earlier.kind, project, earlier.stage).busy) return;
      const mine = visit;
      set(project, { kind, stage: { stage: 'asked' } });
      const asked = await askRequest(kind, project, deps.token, get);
      if (mine !== visit) return;
      if ('failed' in asked) return set(project, { kind, stage: { stage: 'failed', failure: asked.failed } });
      // `followRequest` never reports `written`: it is this page that knows the Request is on disk.
      set(project, { kind, stage: { stage: 'written' } });
      followers.set(
        project,
        followRequest(
          asked.written.id,
          asked.written.maxAge,
          (stage) => {
            followers.delete(project);
            set(project, { kind, stage });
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
    },
  };
}
