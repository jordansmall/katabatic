// What each Project's pause or resume has come to, and the length being typed for a pause, held outside the cards so
// both outlive their redraws. Nothing here knows Preact.

import { pauseMark, type PauseAction, type PauseStage } from '../meaning/actions.ts';
import { changePause } from './actions.ts';
import type { Live, LivePause } from '../meaning/live.ts';
import { realFetch, type Fetch } from './fetch.ts';

export type PauseState = { action: PauseAction; stage: PauseStage };

export type PausesDeps = {
  token: string;
  get?: Fetch;
  /** Milliseconds from a clock that does not go back. */
  now: () => number;
  /** The Live view the poller holds now, as the poller delivered it. */
  live: () => Live | null;
  /** Called whenever a Project's stage or typed length changes. */
  changed: () => void;
};

// How long an answer covers the Live view at most. The Live view reads the pause file itself and the file is written
// before the answer, so only a poll already in flight when the answer arrived can still show the old pause, and polls
// run one at a time: a few polls (one a second) are enough.
export const COVER_MS = 3_000;

// Two pauses are the same fact when both are none, or both end together: Katabatic's status file words `made` and `origin` its own way.
const same = (a: LivePause | null, b: LivePause | null): boolean => (a === null || b === null ? a === b : a.ends === b.ends);

export function createPauses(deps: PausesDeps) {
  const get = deps.get ?? realFetch;
  const stages = new Map<string, PauseState>();
  const lengths = new Map<string, string>();
  // Counts the pages left, so an answer can tell that the page it was asked from is gone.
  let visit = 0;
  // The pause each answer gave, for the card to show until the Live view is known to have caught up. `seen` is the Live
  // view held when the answer arrived (whatever it says may predate the change), `fresh` counts the Live views
  // delivered since, and `until` is when the cover stops regardless (`deps.now()` milliseconds).
  const gave = new Map<string, { pause: LivePause | null; seen: Live | null; fresh: number; until: number }>();

  const set = (project: string, state: PauseState): void => {
    stages.set(project, state);
    deps.changed();
  };

  return {
    /** The latest stage of each Project's pause or resume, by Project name. */
    stages: (): ReadonlyMap<string, PauseState> => stages,
    /** The length typed for each Project's pause, as typed, by Project name. */
    lengths: (): ReadonlyMap<string, string> => lengths,
    type(project: string, text: string): void {
      lengths.set(project, text);
      deps.changed();
    },
    /**
     * `live` with the pause each answer gave in place of the Live view's. The Live view reads the pause file, so only a
     * poll that read it before the write still shows the old pause. Only a Live view delivered after the answer can
     * agree with it: the one held when it arrived may be from before the change, and the same pause then proves
     * nothing. The cover ends when such a view agrees, at the second such view (only the first can be from a poll that
     * began before the answer), or after `COVER_MS`.
     */
    apply(live: Live): Live {
      let projects = live.projects;
      for (const [name, one] of gave) {
        const at = projects.findIndex((project) => project.name === name);
        const project = projects[at];
        if (project === undefined) continue;
        const delivered = live !== one.seen;
        if (delivered) {
          one.seen = live;
          one.fresh += 1;
        }
        if (deps.now() >= one.until || (delivered && same(project.pause, one.pause)) || one.fresh >= 2) {
          gave.delete(name);
          continue;
        }
        projects = projects.map((candidate, index) => (index === at ? { ...project, pause: one.pause } : candidate));
      }
      return projects === live.projects ? live : { ...live, projects };
    },
    /** For when the page is left: its marks are of a page since gone, but a length half typed is the reader's. */
    leave(): void {
      visit += 1;
      stages.clear();
    },
    /** Pauses or resumes `project` unless an earlier one of it is still waiting on the Dashboard. */
    async change(action: PauseAction, project: string): Promise<void> {
      const earlier = stages.get(project);
      if (earlier !== undefined && pauseMark(earlier.action, project, earlier.stage)?.busy === true) return;
      const mine = visit;
      set(project, { action, stage: { stage: 'asked' } });
      const changed = await changePause(action, project, lengths.get(project) ?? null, deps.token, get);
      if ('failed' in changed) return mine === visit ? set(project, { action, stage: { stage: 'failed', failure: changed.failed } }) : undefined;
      lengths.delete(project);
      gave.set(project, { pause: changed.done.pause, seen: deps.live(), fresh: 0, until: deps.now() + COVER_MS });
      // The Project's new state is true on any page; only the mark belongs to the page it was asked from.
      if (mine === visit) set(project, { action, stage: { stage: 'done' } });
    },
  };
}
