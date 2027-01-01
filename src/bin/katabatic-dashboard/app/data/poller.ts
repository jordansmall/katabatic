// The Live view and the page's list as the page last knew them, kept up to date by asking the API.
// Nothing here knows Preact; a subscriber is told of each change and reads the snapshot.

import type { EventsPage } from '../meaning/events.ts';
import { mayLoadOlder as mayLoadOlderEvents, nextThrough as nextThroughEvent, olderLoaded as olderEventsLoaded } from '../meaning/events-page.ts';
import { mayLoadOlder, nextThrough, olderLoaded, type History } from '../meaning/history.ts';
import { openedChild } from '../meaning/ledger.ts';
import type { Live } from '../meaning/live.ts';
import { rawQuery, type PageQuery } from '../meaning/query.ts';
import { loadChild, type ChildAnswer } from './child.ts';
import { feedUrl, loadEvents, type FeedAnswer } from './feed.ts';
import { realFetch, type Fetch } from './fetch.ts';
import { historyUrl, loadHistory, type HistoryAnswer } from './history.ts';
import { loadLive } from './live.ts';
import { loadProjects, type ProjectsAnswer } from './projects.ts';

/**
 * What the page knows, and whether it is still so. `list` is the Events page's and `projects` the Projects page's;
 * `child` is the Child page's and `history` the Ledger's. Only the one of the page on show is kept up to date. `updated`: a newer build is serving it, or the server answered in
 * a shape this build cannot read; what is on show is then what it last trusted, and nothing more is asked.
 */
export type Snapshot = {
  live: Live | null;
  list: FeedAnswer | null;
  projects: ProjectsAnswer | null;
  child: ChildAnswer | null;
  history: HistoryAnswer | null;
  /** Changes with every History answer that is not a Live refresh (a filter move, a seed, an older load, a page left), so a draw under a new generation is not news to the reader. */
  historyGeneration: number;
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
  /** The id of the Child the page on show is of; unset on any other page. */
  wantsChild?: string;
  /** The Child's first answer, if the page was served with it. */
  child?: ChildAnswer | null;
  /** True on the Ledger, which asks for History, at `query`, when Live names another version of it. */
  wantsHistory?: boolean;
  /** History's first answer, if the page was served with it. */
  history?: HistoryAnswer | null;
  /** Told of the address the list on show (History, or the Events feed) is of once older rows are loaded into it, for the page to put in its own. */
  deepened?: (next: PageQuery) => void;
  /** Told, in words, what an older-rows load did, for the page to announce politely; never of a load that failed. */
  loadedOlder?: (said: string) => void;
  get?: Fetch;
  /** The clock, in milliseconds; the Child is asked for again on its interval by it. */
  now?: () => number;
};

/** What loading older rows is done with for each page that has them. */
type Deeper<P> = {
  wants: () => boolean;
  /** Changes whenever an answer is delivered for the page, so an ask made before is told apart. */
  generation: () => number;
  shown: () => P | null;
  /** The address the page on show is asked for at. */
  address: () => string;
  load: (ask: PageQuery) => Promise<Loaded<P>>;
  adopt: (answer: Loaded<P> & { kind: 'page' }) => void;
  older: (page: P) => string | null;
  mayLoad: (page: P) => boolean;
  through: (page: P) => string | null;
  /** The ids of the rows, `null` for one with none. */
  ids: (page: P) => Array<string | null>;
  said: (added: number, page: P, exhausted?: boolean) => string;
};
type Loaded<P> =
  | { kind: 'page'; page: P; etag: string | null; build: string | null }
  | { kind: 'unavailable'; build: string | null }
  | { kind: 'refused'; why: 'unreadable' | 'failed'; build: string | null };

const PERIOD_MS = 1000;
// Live carries no version of a Child's logs, which the Child's own version covers by their on-disk state, so
// a log that appears or becomes readable is learned only by asking.
const CHILD_REFRESH_MS = 5000;

export function createPoller(deps: PollerDeps) {
  const get = deps.get ?? realFetch;
  const now = deps.now ?? Date.now;
  // Whether the last ask of each was answered; the page is current only when both were.
  let liveHeard = true;
  const refusedAs = (why: 'failed' | 'unreadable'): boolean =>
    [deps.list, deps.projects, deps.history].some((answer) => answer?.kind === 'refused' && answer.why === why);
  let listHeard = !refusedAs('failed');
  // Set once, never cleared: the page reloads to be rid of it.
  let updated = refusedAs('unreadable') || (deps.child?.kind === 'refused' && deps.child.why === 'unreadable');
  // What the page on show asks for; a move to another page changes it.
  let wantsList = deps.wantsList !== false;
  let wantsProjects = deps.wantsProjects === true;
  // Bumped whenever an answer is delivered for the Projects page: a request asked before it is of a page since left and come back to, which `wantsProjects` alone cannot tell.
  let projectsAsk = 0;
  let wantsChild: string | null = deps.wantsChild ?? null;
  let wantsHistory = deps.wantsHistory === true;
  // Bumped whenever an answer is delivered for the Ledger, so one asked before it is told apart from one of the page now on show.
  let historyAsk = 0;
  // The same for the Events page.
  let listAsk = 0;
  // The same for the Child page, which is also told apart by which Child it is of.
  let childAsk = 0;
  // The address the list on show is of; the list is asked for at this one.
  let query = deps.query;
  let snapshot: Snapshot = { live: deps.live, list: deps.list, projects: deps.projects ?? null, child: deps.child ?? null, history: deps.history ?? null, historyGeneration: historyAsk, current: listHeard, updated };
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
  // A Child has no version in the Live view. It is asked for again whenever Live names another version of the events,
  // and, since its logs can change without that, every CHILD_REFRESH_MS. This is the events version it was last asked
  // at, or `null` when not yet asked since it was set. A Child the page carried is current at the events version the
  // page was served with, so it is not asked for in the first round.
  let childAt: string | null = deps.child?.kind === 'page' ? (deps.live?.versions.events ?? null) : null;
  let childAskedAt = now();
  // The version the Child on show is of: its own ETag.
  let childVersion: string | null = deps.child?.kind === 'page' ? deps.child.etag : null;
  // History's own ETag is the version Live's `versions.history` names, whatever the query; `sameForHistory` is `sameFor` for it.
  let historyVersion: string | null = deps.history?.kind === 'page' ? deps.history.etag : null;
  let sameForHistory: string | null = null;
  // Whether a load of older rows is queued or out: one at a time.
  let olderOut = false;
  // When a load failed, left for the first poll tick a period or more after to ask for again; `null` when none waits.
  let olderFailedAt: number | null = null;
  // The cursor, at the address it was asked at, whose page named no row to load through: asking at both again would only give the same.
  let olderEmpty: { address: string; cursor: string } | null = null;
  let chain: Promise<void> = Promise.resolve();
  let wait: unknown = null;
  let started = false;
  const listeners = new Set<(snapshot: Snapshot) => void>();

  const update = (next: Partial<Snapshot>): void => {
    snapshot = { ...snapshot, ...next, historyGeneration: historyAsk, current: liveHeard && listHeard, updated };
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
      told.child === snapshot.child &&
      told.history === snapshot.history &&
      told.historyGeneration === snapshot.historyGeneration &&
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
      await syncChild(snapshot.live.versions.events);
      await syncHistory(snapshot.live.versions.history);
      if (olderFailedAt !== null && now() - olderFailedAt >= PERIOD_MS && !olderOut) {
        olderFailedAt = null;
        olderOut = true;
        try {
          await deepenShown();
        } finally {
          olderOut = false;
        }
      }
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

  /** Asks for the Child on show when `wanted`, the version of the events Live now names, is not the one it was last asked at, or it was last asked CHILD_REFRESH_MS ago. */
  async function syncChild(wanted: string): Promise<void> {
    const id = wantsChild;
    if (updated || id === null || (wanted === childAt && now() - childAskedAt < CHILD_REFRESH_MS)) return;
    const asked = childAsk;
    const answer = await loadChild(id, childVersion ?? undefined, get);
    if (outdated(answer.build, answer.kind === 'refused' && answer.why === 'unreadable')) return;
    // The page moved to another meanwhile: this answer is of the one it left.
    if (id !== wantsChild || asked !== childAsk) return;
    const failed = answer.kind === 'refused' && answer.why === 'failed';
    listHeard = !failed;
    if (failed) {
      update(snapshot.child === null ? { child: answer } : {});
      return;
    }
    childAt = wanted;
    childAskedAt = now();
    if (answer.kind === 'same') {
      update({});
      return;
    }
    childVersion = answer.kind === 'page' ? answer.etag : null;
    update({ child: answer });
  }

  /** Asks for History at the page's query when `wanted`, the version the server now names, is not the one on show. */
  async function syncHistory(wanted: string): Promise<void> {
    if (updated || !wantsHistory || wanted === historyVersion || wanted === sameForHistory) return;
    const asked = historyAsk;
    const answer = await loadHistory(query, historyVersion ?? undefined, get);
    if (outdated(answer.build, answer.kind === 'refused' && answer.why === 'unreadable')) return;
    // The page moved to another address, or another page, meanwhile: this answer is of the one it left.
    if (!wantsHistory || asked !== historyAsk) return;
    const failed = answer.kind === 'refused' && answer.why === 'failed';
    listHeard = !failed;
    if (answer.kind === 'same') sameForHistory = wanted;
    if (answer.kind === 'same' || failed) {
      update(failed && snapshot.history === null ? { history: answer } : {});
      return;
    }
    sameForHistory = null;
    historyVersion = answer.kind === 'page' && answer.etag !== null ? answer.etag : wanted;
    update({ history: answer });
  }

  /** `alongside` is what moves with the answer, so one change tells it all once. */
  function showHistory(answer: HistoryAnswer & { build?: string | null }, alongside: Partial<Snapshot> = {}): void {
    historyAsk++;
    olderFailedAt = null;
    if (outdated(answer.build ?? null, answer.kind === 'refused' && answer.why === 'unreadable')) {
      announce();
      return;
    }
    const failed = answer.kind === 'refused' && answer.why === 'failed';
    listHeard = !failed;
    sameForHistory = null;
    historyVersion = answer.kind === 'page' ? answer.etag : failed ? null : (snapshot.live?.versions.history ?? null);
    update({ ...alongside, history: answer });
    announce();
  }

  const deeperHistory: Deeper<History> = {
    wants: () => wantsHistory,
    generation: () => historyAsk,
    shown: () => (snapshot.history?.kind === 'page' ? snapshot.history.page : null),
    address: () => historyUrl(query),
    load: (ask) => loadHistory(ask, undefined, get),
    adopt: showHistory,
    older: (page) => page.older,
    mayLoad: mayLoadOlder,
    through: nextThrough,
    ids: (page) => page.rows.flatMap((row) => (row.row === 'child' ? [row.id] : [])),
    said: olderLoaded,
  };

  const deeperEvents: Deeper<EventsPage> = {
    wants: () => wantsList,
    generation: () => listAsk,
    shown: () => (snapshot.list?.kind === 'page' ? snapshot.list.page : null),
    address: () => feedUrl(query),
    load: (ask) => loadEvents(ask, undefined, get),
    adopt: show,
    older: (page) => page.older,
    mayLoad: mayLoadOlderEvents,
    through: nextThroughEvent,
    ids: (page) => page.events.map((entry) => entry.id),
    said: olderEventsLoaded,
  };

  /** Loads older rows into the page on show, whichever has them. */
  const deepenShown = (): Promise<void> => (wantsHistory ? deepen(deeperHistory) : deepen(deeperEvents));

  /**
   * Loads the next older page: asks for it at `before=older` only to learn its last row, then for every row down
   * to that one at `through=`, which replaces what is on show. Neither ask carries an ETag, or the server would answer
   * "same" and the page would keep the shorter one.
   */
  async function deepen<P>(side: Deeper<P>): Promise<void> {
    const page = side.shown();
    if (updated || !side.wants() || page === null || !side.mayLoad(page) || (olderEmpty?.cursor === side.older(page) && olderEmpty.address === side.address())) return;
    const cursor = side.older(page) as string;
    const asked = side.generation();
    const asking = side.address();
    let moved = false;
    const hear = async (ask: PageQuery): Promise<(Loaded<P> & { kind: 'page' }) | null> => {
      const answer = await side.load(ask);
      if (outdated(answer.build, answer.kind === 'refused' && answer.why === 'unreadable')) return null;
      // The page moved to another address, or another page, meanwhile: this answer is of the one it left.
      if (!side.wants() || asked !== side.generation()) {
        moved = true;
        return null;
      }
      if (answer.kind === 'page') return answer;
      // Asked for again at the first poll tick a period on, not at once: the server is likely still down.
      olderFailedAt = now();
      if (answer.kind === 'refused') {
        listHeard = false;
        update({});
      }
      return null;
    };
    // A move that left the address as it was (another Child opened) drops the answer but not the need: the marker
    // reports only a change of intersection, so nothing else would ask again.
    const again = async (): Promise<void> => {
      if (moved && side.wants() && side.address() === asking) await deepen(side);
    };
    const older = await hear(rawQuery(query.without('through').with('before', cursor)));
    if (older === null) return again();
    const last = side.through(older.page);
    if (last === null) {
      olderEmpty = { address: asking, cursor };
      deps.loadedOlder?.(side.said(0, page, true));
      return;
    }
    // A `before=` from an old bookmark stays: the server reads it with `through`, running down to it from that cursor.
    const next = rawQuery(query.without('through').with('through', last));
    const answer = await hear(next);
    if (answer === null) return again();
    // `through` leaves the open Child as it was, so what is adopted is only the address and the deeper page.
    query = next;
    const added = newRows(side.ids(side.shown() ?? page), side.ids(answer.page));
    side.adopt(answer);
    if (deps.loadedOlder) {
      const said = side.said(added, answer.page);
      if (said !== '') deps.loadedOlder(said);
    }
    deps.deepened?.(next);
  }

  /**
   * How many of the `adopted` rows are older than those `shown`, by id; those with none cannot be told apart, so only a surplus counts.
   * Counted below the last shown row that `adopted` also holds: the page runs from the newest row, so one that arrived since
   * the last poll sits above it and is not older. Taken against the snapshot at adoption, so a refresh that landed meanwhile is not counted twice.
   * With no such row all of `adopted` counts; a load asks from the shown page's own last row, so `adopted` holds one.
   */
  function newRows(all: Array<string | null>, adopted: Array<string | null>): number {
    const named = new Set<string | null>(adopted.filter((id) => id !== null));
    let anchor = all.length - 1;
    while (anchor >= 0 && !named.has(all[anchor] ?? null)) anchor--;
    const onShow = all.slice(anchor + 1);
    const tail = anchor < 0 ? adopted : adopted.slice(adopted.indexOf(all[anchor] ?? null) + 1);
    const known = new Set(onShow);
    const unnamed = (ids: Array<string | null>): number => ids.filter((id) => id === null).length;
    return tail.filter((id) => id !== null && !known.has(id)).length + Math.max(0, unnamed(tail) - unnamed(onShow));
  }

  /** A page that is not the Ledger: what is still out for History is of a page left. */
  function leaveHistory(): void {
    wantsHistory = false;
    historyAsk++;
    olderFailedAt = null;
  }

  function showChild(id: string, answer: ChildAnswer & { build?: string | null }): void {
    wantsList = false;
    wantsProjects = false;
    wantsChild = id;
    childAsk++;
    if (outdated(answer.build ?? null, answer.kind === 'refused' && answer.why === 'unreadable')) {
      announce();
      return;
    }
    const failed = answer.kind === 'refused' && answer.why === 'failed';
    listHeard = !failed;
    // What the page was told is current as of the events Live names now; a failure is asked for again at the next poll.
    childAt = failed ? null : (snapshot.live?.versions.events ?? null);
    childAskedAt = now();
    childVersion = answer.kind === 'page' ? answer.etag : null;
    update({ child: answer });
    announce();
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
    listAsk++;
    olderFailedAt = null;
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
      wantsChild = null;
      leaveHistory();
      childAsk++;
      show(answer);
    },
    /** The page moved to the Projects page, whose facts `answer` is. */
    navigateProjects(answer: ProjectsAnswer & { build?: string | null }): void {
      wantsList = false;
      wantsProjects = true;
      wantsChild = null;
      leaveHistory();
      childAsk++;
      showProjects(answer);
    },
    /** The Projects page's own first answer, if it arrives after the poller started; ignored if the poller got there first. */
    seedProjects(answer: ProjectsAnswer & { build?: string | null }): void {
      if (snapshot.projects !== null) return;
      showProjects(answer);
    },
    /** The page moved to the Child page of `id`, whose facts `answer` is. */
    navigateChild(id: string, answer: ChildAnswer & { build?: string | null }): void {
      leaveHistory();
      showChild(id, answer);
    },
    /** The Child page's own first answer, if it arrives after the poller started; ignored if the poller got there first. */
    seedChild(id: string, answer: ChildAnswer & { build?: string | null }): void {
      if (snapshot.child !== null) return;
      showChild(id, answer);
    },
    /**
     * The page moved to the Ledger at `next`, whose History `answer` is; a move to another query of it comes here too,
     * and the Child `next` opens is asked for.
     * Taken at once, as `navigate` is: an ask still out is of the address it left.
     */
    navigateHistory(next: PageQuery, answer: HistoryAnswer & { build?: string | null }): void {
      query = next;
      wantsList = false;
      wantsProjects = false;
      wantsHistory = true;
      const open = openedChild(next);
      let alongside: Partial<Snapshot> = {};
      // The Child already open stays on show through a move of the Ledger's tab or view; another is not drawn from the one left.
      if (open !== wantsChild) {
        wantsChild = open;
        childAsk++;
        childVersion = null;
        childAt = null;
        childAskedAt = now();
        alongside = { child: null };
        if (open !== null) {
          void enqueue(async () => {
            if (snapshot.live) await syncChild(snapshot.live.versions.events);
            announce();
          });
        }
      }
      showHistory(answer, alongside);
    },
    /** The Ledger's own first answer, if it arrives after the poller started; ignored if the poller got there first. */
    seedHistory(answer: HistoryAnswer & { build?: string | null }): void {
      if (snapshot.history !== null) return;
      showHistory(answer);
    },
    /** The version of the events the Child on show was last known current at, which a page left is held for. */
    childSeenAt: (): string | null => childAt,
    /** Loads the next older page of whichever list is on show (History or Events) into it, if there is one to load. */
    loadOlder(): void {
      if (olderOut || olderFailedAt !== null) return;
      olderOut = true;
      void enqueue(async () => {
        try {
          await deepenShown();
        } finally {
          olderOut = false;
        }
        announce();
      });
    },
    /** Settles once every request asked for so far has been answered. */
    idle: (): Promise<void> => chain,
  };
}
