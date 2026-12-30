export type Moment = {
  trigger: 'click' | 'hidden' | 'idle';
  idleMs: number;
  typing: boolean;
  menuOpen: boolean;
};

export const idleBeforeReload = 5_000;

export function reloadNow(moment: Moment): boolean {
  if (moment.typing) return false;
  if (moment.trigger === 'click') return true;
  if (moment.menuOpen) return false;
  return moment.trigger === 'hidden' || moment.idleMs >= idleBeforeReload;
}

// `stored` names the build a reload was last made from. A page without a build is told apart as ''.
export function reloadedBefore(stored: string | null, build: string | null): boolean {
  return stored !== null && stored === (build ?? '');
}
