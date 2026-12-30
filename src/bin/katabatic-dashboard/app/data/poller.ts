// The Live view and the page's list as the page last knew them, kept up to date by asking the API.
// Nothing here knows Preact; a subscriber is told of each change and reads the snapshot.

import type { Live } from '../meaning/live.ts';
import type { PageQuery } from '../meaning/query.ts';
import { loadEvents, type FeedAnswer } from './feed.ts';
import { realFetch, type Fetch } from './fetch.ts';
import { loadLive } from './live.ts';
import { loadProjects, type ProjectsAnswer } from './projects.ts';

/**
 * What the page knows, and whether it is still so. `list` is the Events page's and `projects` the Projects page's;
 * only the one of the page on show is kept up to date. `updated`: a newer build is serving it, or the server answered in
 * a shape this build cannot read; what is on show is then what it last trusted, and nothing more is asked.
 */
export type Snapshot = {
  live: Live | null;
  list: FeedAnswer | null;
  projects: ProjectsAnswer | null;
  current: boolean;
  updated: boolean;
};

export type Timer = { set(fn: () => void, ms: number): unknown; clear(handle: unknown): void };

export type PollerDeps = {
  query: PageQuery;
  timer: Timer;
  visible: () => boolean;
  /** What the page was served with: the inlined Live view, and the list's first answer if it is already here. */
  live: Live | null;
  list: FeedAnswer | null;
  /** The build that served the page, as its HTML names it; `null` when it names none, so no build is then a different one. */
  build: string | null;
  /** Called after each round of asking in which the page's own build was heard and the page is not updated, whether or not anything changed. */
  answered?: () => void;
  /** The Projects facts' first answer, if the page was served with them. */
  projects?: ProjectsAnswer | null;
  /** False on a page that has no list, which never asks for one. */
  wantsList?: boolean;
  /** True on the Projects page, which asks for the facts Live leaves out. */
  wantsProjects?: boolean;
  get?: Fetch;
};

const PERIOD_MS = 1000;

export function createPoller(deps: PollerDeps) {
  const get = deps.get ?? realFetch;
  // Whether the last ask of each was answered; the page is current only when both were.
  let liveHeard = true;
  const refusedAs = (why: 'failed' | 'unreadable'): boolean =>
    [deps.list, deps.projects].some((answer) => answer?.kind === 'refused' && answer.why === why);
  let listHeard = !refusedAs('failed');
  // Set once, never cleared: the page reloads to be rid of it.
  let updated = refusedAs('unreadable');
  // What the page on show asks for; a move to another page changes it.
  let wantsList = deps.wantsList !== false;
  let wantsProjects = deps.wantsProjects === true;
  // Bumped whenever an answer is delivered for the Projects page: a request asked before it is of a page since left and come back to, which `wantsProjects` alone cannot tell.
  let projectsAsk = 0;
  // The address the list on show is of; the list is asked for at this one.
  let query = deps.query;
  let snapshot: Snapshot = { live: deps.live, list: deps.list, projects: deps.projects ?? null, current: listHeard, updated };
  let told = snapshot;
  let liveEtag: string | null = null;
  // The version the list on show is of: its own ETag, which is what the Live view's `versions.events` names.
  let listVersion: string | null = deps.list?.kind === 'page' ? deps.list.etag : null;
  // The version Live named when the list answered "same". The list on show is current at its own tag, not at that
  // one, so `listVersion` stays; this only stops the same question being put every second until Live names another.
  let sameFor: string | null = null;
  // The same for the Projects facts, whose version is Live's `versions.projects`.
  let projectsVersion: string | null = deps.projects?.kind === 'page' ? deps.projects.etag : null;
  let sameForProjects: string | null = null;
  let chain: Promise<void> = Promise.resolve();
  let wait: unknown = null;
  let started = false;
  const listeners = new Set<(snapshot: Snapshot) => void>();

  const update = (next: Partial<Snapshot>): void => {
    snapshot = { ...snapshot, ...next, current: liveHeard && listHeard, updated };
  };

  // A build that is not named, or a page that does not know its own, is not a different one.
  const differs = (build: string | null): boolean => deps.build !== null && build !== null && build !== deps.build;

  /** Whether the answer shows a newer build is serving; if so the page stops there and what it holds is not touched. */
  const outdated = (build: string | null, unreadable: boolean): boolean => {
    if (updated || differs(build) || unreadable) {
      updated = true;
      if (wait !== null) deps.timer.clear(wait);
      wait = null;
      update({});
    }
    return updated;
  };

  // Told only of what differs from what it was last told, once for all that one round of asking changed:
  // an answer of "same", or the same Live view again, is not news.
  const announce = (): void => {
    const same =
      told.list === snapshot.list &&
      told.projects === snapshot.projects &&
      told.current === snapshot.current &&
      told.updated === snapshot.updated &&
      JSON.stringify(told.live) === JSON.stringify(snapshot.live);
    if (same) return;
    told = snapshot;
    for (const listener of listeners) listener(snapshot);
  };

  const schedule = (): void => {
    if (!started || updated || !deps.visible() || wait !== null) return;
    wait = deps.timer.set(() => {
      wait = null;
      void run();
    }, PERIOD_MS);
  };

  // The next ask is waited for from when this one settles, so a slow server is never asked faster than it answers.
  const run = (): Promise<void> => (chain = enqueue(poll).then(schedule));

  // One request at a time: whatever asks while another is out waits for it.
  const enqueue = (job: () => Promise<void>): Promise<void> => (chain = chain.then(job));

  async function poll(): Promise<void> {
    await ask();
    announce();
  }

  async function ask(): Promise<void> {
    if (updated) return;
    const answer = await loadLive(liveEtag ?? undefined, get);
    if (outdated(answer.build, answer.kind === 'unreadable')) return;
    liveHeard = answer.kind !== 'failed';
    if (answer.kind === 'live') {
      liveEtag = answer.etag;
      update({ live: answer.live });
    } else {
      update({});
    }
    if (answer.kind !== 'failed' && snapshot.live) {
      await syncList(snapshot.live.versions.events);
      await syncProjects(snapshot.live.versions.projects);
    }
    // A whole round that left the page not updated and named no other build (a header-less answer too) counts as its own build answering.
    if (liveHeard && !updated) deps.answered?.();
  }

  /** Asks for the list when `wanted`, the version the server now names, is not the one the list on show is of. */
  async function syncList(wanted: string): Promise<void> {
    if (updated || !wantsList || wanted === listVersion || wanted === sameFor) return;
    const asked = query;
    const answer = await loadEvents(asked, listVersion ?? undefined, get);
    if (outdated(answer.build, answer.kind === 'refused' && answer.why === 'unreadable')) return;
    // The page moved to another address meanwhile: this answer is of the one it left.
    if (asked !== query) return;
    const failed = answer.kind === 'refused' && answer.why === 'failed';
    listHeard = !failed;
    if (answer.kind === 'same') sameFor = wanted;
    if (answer.kind === 'same' || failed) {
      // What the page last knew stays on show; the refusal is shown only when it knew nothing.
      update(failed && snapshot.list === null ? { list: answer } : {});
      return;
    }
    sameFor = null;
    // A list the server gave no version for, or none at all, is not asked for again until the version moves.
    listVersion = answer.kind === 'page' && answer.etag !== null ? answer.etag : wanted;
    update({ list: answer });
  }

  /** Asks for the Projects facts when `wanted`, the version the server now names, is not the one on show. */
  async function syncProjects(wanted: string): Promise<void> {
    if (updated || !wantsProjects || wanted === projectsVersion || wanted === sameForProjects) return;
    const asked = projectsAsk;
    const answer = await loadProjects(projectsVersion ?? undefined, get);
    if (outdated(answer.build, answer.kind === 'refused' && answer.why === 'unreadable')) return;
    // The page moved to another meanwhile: this answer is of the one it left.
    if (!wantsProjects || asked !== projectsAsk) return;
    const failed = answer.kind === 'refused' && answer.why === 'failed';
    listHeard = !failed;
    if (answer.kind === 'same') sameForProjects = wanted;
    if (answer.kind === 'same' || failed) {
      update(failed && snapshot.projects === null ? { projects: answer } : {});
      return;
    }
    sameForProjects = null;
    projectsVersion = answer.kind === 'page' && answer.etag !== null ? answer.etag : wanted;
    update({ projects: answer });
  }

  function showProjects(answer: ProjectsAnswer & { build?: string | null }): void {
    projectsAsk++;
    if (outdated(answer.build ?? null, answer.kind === 'refused' && answer.why === 'unreadable')) {
      announce();
      return;
    }
    const failed = answer.kind === 'refused' && answer.why === 'failed';
    listHeard = !failed;
    sameForProjects = null;
    projectsVersion = answer.kind === 'page' ? answer.etag : failed ? null : (snapshot.live?.versions.projects ?? null);
    update({ projects: answer });
    announce();
  }

  function show(answer: FeedAnswer & { build?: string | null }): void {
    if (outdated(answer.build ?? null, answer.kind === 'refused' && answer.why === 'unreadable')) {
      announce();
      return;
    }
    const failed = answer.kind === 'refused' && answer.why === 'failed';
    listHeard = !failed;
    sameFor = null;
    listVersion = answer.kind === 'page' ? answer.etag : failed ? null : (snapshot.live?.versions.events ?? null);
    update({ list: answer });
    announce();
  }

  return {
    snapshot: (): Snapshot => snapshot,
    subscribe(listener: (snapshot: Snapshot) => void): () => void {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    start(): void {
      started = true;
      schedule();
    },
    /** To be called on `visibilitychange`: nothing is asked while hidden, and the page asks at once when shown. */
    visibilityChanged(): void {
      if (!started || updated) return;
      if (wait !== null) deps.timer.clear(wait);
      wait = null;
      if (deps.visible()) void run();
    },
    /**
     * The server's version of the list, however it came to be known: the poller's own asks end here, and so could
     * a push of the same versions. The list is asked for if the version differs from the one on show.
     */
    versionMoved(events: string): void {
      void enqueue(async () => {
        await syncList(events);
        announce();
      });
    },
    /** The page's own first answer for the list, if it arrives after the poller started; ignored if the poller got there first. */
    seedList(answer: FeedAnswer & { build?: string | null }): void {
      if (snapshot.list !== null) return;
      show(answer);
    },
    /**
     * The page moved to the Events page at `next`, whose list `answer` is. Taken at once, not behind the request in
     * flight: that one is of the old address and is dropped when it lands. No ETag of the old address is ever sent
     * for the new one, since the server's version of the list ignores the query.
     */
    navigate(next: PageQuery, answer: FeedAnswer & { build?: string | null }): void {
      query = next;
      wantsList = true;
      wantsProjects = false;
      show(answer);
    },
    /** The page moved to the Projects page, whose facts `answer` is. */
    navigateProjects(answer: ProjectsAnswer & { build?: string | null }): void {
      wantsList = false;
      wantsProjects = true;
      showProjects(answer);
    },
    /** The Projects page's own first answer, if it arrives after the poller started; ignored if the poller got there first. */
    seedProjects(answer: ProjectsAnswer & { build?: string | null }): void {
      if (snapshot.projects !== null) return;
      showProjects(answer);
    },
    /** Settles once every request asked for so far has been answered. */
    idle: (): Promise<void> => chain,
  };
}
