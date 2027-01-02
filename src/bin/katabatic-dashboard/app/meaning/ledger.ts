// The Ledger's meaning, from the Live view alone: the headline, the Slots, the Running cards, the
// Projects' lines and the Last 24 hours, as plain values for the Presentation to draw. The History
// below them is `history.ts`'s.

import { eventsUnavailable, type Explanation } from './chrome.ts';
import { paletteSlot } from './events-page.ts';
import { childLogLink } from './history.ts';
import type { Live, LiveChild, LiveProject, LiveSlot } from './live.ts';
import { NO_STATUS, stateWord, type Tone } from './projects.ts';
import type { PageQuery } from './query.ts';
import { isPlain } from './sentences.ts';
import { cardMoment, clockMoment, type Moment } from './times.ts';
import { ciHref, repositoryOf } from './tracker.ts';
import { compactDuration } from '../wording.ts';

/** A busy card's `holder` is the Child's number and id, each null while unread, and whether it is a leftover; `holderChanged` compares them, for a card's fade. */
export type SlotItem =
  | { key: string; kind: 'free'; text: string }
  | {
      key: string;
      holder: { child: number | null; id: string | null; leftover: boolean };
      kind: 'busy';
      project: { name: string; colour: number };
      /** The second line of the card: the work, then its build or pass, then waiting on CI. */
      work: string;
      /** The Child's page, when its id can be linked. */
      open: string | null;
    };

export type RunningCard = {
  /** The Child's id, which stays with the card as the Slots around it change. */
  key: string | null;
  project: { name: string; colour: number };
  /** The Security source a security Child sweeps when it has no issue; `claiming` when it has neither yet. */
  issue: { text: string; href: string | null };
  kind: string | null;
  /** The chip: the pass, or building the Box image. */
  progress: string | null;
  /** Waiting on CI, linked to its run when it can be, else its pull request. */
  ci: { text: string; href: string | null } | null;
  /** Waiting out a limit of the Model account. */
  waiting: string | null;
  /** The last three lines of the Child log, as the lines they are; none when it has no log or the log is blank. */
  peek: string | null;
  /** How long it has run, with the instant it started behind it; none when no start reads. */
  since: { text: string; moment: Moment } | null;
  /** The run line's link to the Child's logs on the Ledger, when its id can be linked: it opens them, or closes them while `shown`. */
  log: { text: string; href: string; shown: boolean } | null;
  /** The id to ask an abort of the Child by, only when the Dashboard has actions on: an offer, not a state of the Child. */
  abortOffer: string | null;
};

export type Running = {
  cards: RunningCard[];
  /** What Running says with no card. */
  empty: string | null;
  /** Why the Events database could not say more of the cards; only with cards. */
  unavailable: Explanation | null;
};

export type ProjectLine = {
  name: string;
  /** The Project's card, keeping only the settings; none for a name a link cannot carry. */
  href: string | null;
  colour: number;
  state: { word: string; tone: Tone };
  /** When a Paused Project resumes; not said of a Project that is disabled or asleep, which outrank Paused. */
  until: { text: string; moment: Moment | null } | null;
};

export type LedgerStatus =
  | { kind: 'no-status'; message: string }
  | { kind: 'status'; headline: string; slots: { items: SlotItem[]; width: number }; projects: ProjectLine[]; running: Running };
export type UsageBar = {
  /** Epoch seconds the half hour begins; stable while the bar is on show. */
  start: number;
  /** What the bar says on hover and to a screen reader. */
  label: string;
  /** The half hour is not covered by the Events database, which is not the same as nothing running. */
  noData: boolean;
  /** Each Project's share, as a percentage of the chart's height. */
  fills: { project: string; colour: number; height: number }[];
};

export type UsageView =
  | { kind: 'unavailable'; explanation: Explanation }
  | { kind: 'usage'; summary: string; bars: UsageBar[]; axis: string[] };

export type LedgerView = { status: LedgerStatus; usage: UsageView };

const WORDS = ['zero', 'one', 'two', 'three', 'four', 'five', 'six', 'seven', 'eight', 'nine', 'ten', 'eleven', 'twelve'];

/** Zero to twelve as words, anything larger as digits. */
const count = (n: number): string => WORDS[n] ?? String(n);

const capitalised = (text: string): string => text.charAt(0).toUpperCase() + text.slice(1);

function headline(live: Live): string {
  const slots = live.pool?.slots ?? [];
  const busy = slots.filter((slot) => slot.state === 'busy').length;
  const size = live.pool?.size ?? 0;
  return capitalised(busy === 0 ? `all ${count(size)} slots are free.` : `${count(busy)} of ${count(size)} slots in use.`);
}

/** The Live Child that holds `slot`. */
const childOf = (live: Live, slot: LiveSlot): LiveChild | undefined => live.children.find((child) => child.slot === slot.slot);

const optional = (text: string | null): string[] => (text === null ? [] : [text]);

const WAITING_ON_CI = 'waiting on CI';
const BUILDING_IMAGE = 'building its Box image';

/** The words for a Box phase; one this build does not know is as reported. */
function passWords(phase: string): string {
  if (phase === 'initial') return 'initial pass';
  if (phase === 'conflict-resolve') return 'resolving conflicts';
  const fix = /^fix-pass-([0-9]+)$/.exec(phase);
  return fix === null ? phase : `fix pass ${fix[1]}`;
}

/**
 * What a Child is doing: building its Box image while it does, else its pass. A recover Child runs no
 * pass of its own (but builds an image like any other), and one with no Box yet has none.
 */
function progress(child: LiveChild | undefined): string | null {
  if (child === undefined) return null;
  if (child.building) return BUILDING_IMAGE;
  return child.kind === 'recover' || child.phase === null || child.phase === 'recover' ? null : passWords(child.phase);
}

/** The issue, Security source and kind of the work in a Slot; a Child with neither issue nor Security source has not claimed yet. A leftover has no kind. */
function held(slot: LiveSlot, child: LiveChild | undefined): { issue: number | null; source: string | null; kind: string | null } {
  return {
    issue: child?.issue ?? slot.holder?.issue ?? null,
    source: slot.holder?.source ?? child?.source ?? null,
    kind: child === undefined || child.leftover ? null : child.kind,
  };
}

/** An upper bound on the width of a character in tenths of `ch` (a regular "0") across common `system-ui` fonts, bold included; anything outside ASCII counts a full CJK em plus margin. */
function glyphWidth(c: string): number {
  if ("ijlIftr.,:;'!|()[]{} ".includes(c)) return 8;
  if ('mwMW@%'.includes(c)) return 18;
  if (/[A-Z#+=<>~^&]/.test(c)) return 14;
  return c.charCodeAt(0) < 128 ? 11 : 20;
}

const lineWidth = (text: string): number => [...text].reduce((sum, c) => sum + glyphWidth(c), 0);

/**
 * The width in `ch` of the widest card, for the CSS to size every card from: it cannot make wrapping
 * cards share the width of the widest one's content. The strip is set in proportional `system-ui`, so
 * the estimate errs wide: too narrow would wrap the text. The bold name counts 1.15x: 1.04 for its
 * 0.78rem against the 0.75rem work line, and about 1.1 for weight 600. At least the free card's width.
 */
function slotWidth(items: SlotItem[]): number {
  const widest = items.reduce(
    (most, item) => (item.kind === 'free' ? most : Math.max(most, Math.ceil((lineWidth(item.project.name) * 115) / 100), lineWidth(item.work))),
    lineWidth('free'),
  );
  return Math.ceil(widest / 10);
}

const waitingNote = (reset: number | null, zone: string | undefined): string =>
  reset === null ? 'waiting out a limit' : `waiting out a limit, resets ${clockMoment(reset, zone).text}`;

/** Raw compare: an `open` that is not plain, or names no Child, opens nothing. */
const logLink = (id: string | null, query: PageQuery): RunningCard['log'] => childLogLink(id, query, id !== null && query.get('open') === id);

function runningCard(live: Live, slot: LiveSlot, query: PageQuery, now: number, zone: string | undefined): RunningCard {
  const child = childOf(live, slot);
  const name = slot.holder?.project ?? child?.project ?? '';
  const id = child?.id ?? slot.holder?.id ?? null;
  const { issue, source, kind } = held(slot, child);
  const repository = repositoryOf(live.projects.find((project) => project.name === name)?.tracker);
  return {
    key: id,
    project: { name, colour: paletteSlot(name) },
    issue: issue === null ? { text: source ?? 'claiming', href: null } : { text: `#${issue}`, href: repository === null ? null : `${repository}/issues/${issue}` },
    kind,
    progress: progress(child),
    ci: child?.ciWait ? { text: WAITING_ON_CI, href: ciHref(repository, child.ciWait) } : null,
    waiting: child?.waiting ? waitingNote(child.waiting.reset, zone) : null,
    peek: child?.peek ?? null,
    // A start in the future (a clock set back) is as recent as one can be.
    since: child?.startedAt === undefined || child.startedAt === null ? null : { text: compactDuration(Math.max(0, now - child.startedAt)), moment: clockMoment(child.startedAt, zone) },
    log: logLink(id, query),
    abortOffer: live.actions ? id : null,
  };
}

/** The busy Slots' cards, the oldest start first; Slots that started together, or not at all, keep their order. */
function running(live: Live, query: PageQuery, now: number, zone: string | undefined): Running {
  const busy = (live.pool?.slots ?? []).filter((slot) => slot.state === 'busy');
  const started = (slot: LiveSlot): number | null => childOf(live, slot)?.startedAt ?? null;
  const ordered = busy
    .map((slot) => ({ slot, started: started(slot) }))
    .sort((a, b) => Number(a.started === null) - Number(b.started === null) || (a.started ?? 0) - (b.started ?? 0));
  const cards = ordered.map(({ slot }) => runningCard(live, slot, query, now, zone));
  if (cards.length === 0) return { cards, empty: 'Nothing is running.', unavailable: null };
  return { cards, empty: null, unavailable: live.events === null ? null : eventsUnavailable(live.events.unavailable) };
}

function projectLine(project: LiveProject, settings: string, now: number, zone: string | undefined): ProjectLine {
  const state = stateWord(project);
  // The status file's own text of an end that does not parse is not in the Live view.
  const ends = project.pause?.ends ?? null;
  const moment = ends === null ? null : cardMoment(ends, now, zone);
  return {
    name: project.name,
    href: isPlain(project.name) ? `/projects${settings}#${project.name}` : null,
    colour: paletteSlot(project.name),
    state,
    until:
      state.word !== 'Paused' ? null
      : { text: moment?.text ?? 'an unknown time', moment },
  };
}

const knownAndDiffer = <T>(a: T | null, b: T | null): boolean => a !== null && b !== null && a !== b;

/**
 * Whether a Slot's card now holds something else: a known number or id that differs is a new Child (the number catches a handover
 * before the new id reads, the id a new Katabatic's Child reusing a number), as is a leftover turning live, which never happens to
 * one Child (api.rs SlotHolder::of). An unknown on either side is no change, or a card would fade into itself once its id reads.
 */
export function holderChanged(before: SlotItem, after: SlotItem): boolean {
  if (before.kind !== after.kind) return true;
  if (before.kind === 'free' || after.kind === 'free') return false;
  return (
    knownAndDiffer(before.holder.child, after.holder.child) ||
    knownAndDiffer(before.holder.id, after.holder.id) ||
    (before.holder.leftover && !after.holder.leftover)
  );
}

function slotItem(live: Live, slot: LiveSlot, query: PageQuery): SlotItem {
  const key = String(slot.slot ?? 0);
  if (slot.state !== 'busy') return { key, kind: 'free', text: 'free' };
  const child = childOf(live, slot);
  const { issue, source, kind } = held(slot, child);
  const name = slot.holder?.project ?? '';
  const id = child?.id ?? slot.holder?.id ?? null;
  return {
    key,
    holder: { child: slot.holder?.child ?? child?.child ?? null, id, leftover: slot.holder?.leftover ?? child?.leftover ?? false },
    kind: 'busy',
    project: { name, colour: paletteSlot(name) },
    work: [issue === null ? (source ?? 'claiming') : `#${issue}`, ...optional(kind), ...optional(progress(child)), ...(child?.ciWait ? [WAITING_ON_CI] : [])].join(' · '),
    open: id !== null && isPlain(id) ? `/${query.without('tab').with('open', id)}` : null,
  };
}

/** A value with one decimal. */
const valueText = (value: number): string => value.toFixed(1);

/** `HH:MM–HH:MM`, on the clock in `zone`. */
const rangeText = (start: number, seconds: number, zone: string | undefined): string =>
  `${clockMoment(start, zone).text}–${clockMoment(start + seconds, zone).text}`;

type Bucket = Extract<Live['usage'], { buckets: unknown }>['buckets'][number];

function usageBar(bucket: Bucket, seconds: number, scale: number, zone: string | undefined): UsageBar {
  const range = rangeText(bucket.start, seconds, zone);
  if (bucket.segments === null) return { start: bucket.start, label: `${range}: no data`, noData: true, fills: [] };
  // A fold, since the sum of nothing is -0 and would print as such.
  const total = bucket.segments.reduce((sum, segment) => sum + segment.value, 0);
  const shares = bucket.segments.map((segment) => `${segment.project} ${valueText(segment.value)}`);
  return {
    start: bucket.start,
    label: `${range}: ${valueText(total)} busy Slots${shares.length === 0 ? '' : ` (${shares.join(', ')})`}`,
    noData: false,
    fills: bucket.segments.map((segment) => ({
      project: segment.project,
      colour: paletteSlot(segment.project),
      height: scale > 0 ? (segment.value / scale) * 100 : 0,
    })),
  };
}

function usageView(live: Live, zone: string | undefined): UsageView {
  const { usage } = live;
  if ('unavailable' in usage) return { kind: 'unavailable', explanation: eventsUnavailable(usage.unavailable) };
  const { buckets, bucketSeconds, summary } = usage;
  const first = buckets[0]?.start ?? 0;
  const busiest = summary?.total ?? 0;
  const size = live.pool?.size ?? 0;
  // The Pool's size when there is one; a Pool that shrank below the busiest half hour gives way to it, so no bar spills out of the chart.
  const scale = size > 0 ? Math.max(size, busiest) : busiest;
  return {
    kind: 'usage',
    summary:
      summary === null ? 'no usage recorded yet'
      : `busiest half hour ${rangeText(buckets[summary.busiest]?.start ?? first, bucketSeconds, zone)}, ${valueText(summary.total)} · average ${valueText(summary.mean)} Slots`,
    bars: buckets.map((bucket) => usageBar(bucket, bucketSeconds, scale, zone)),
    // The window's start, every six hours after it, then now.
    axis: [...[0, 6, 12, 18].map((hours) => clockMoment(first + hours * 3600, zone).text), 'now'],
  };
}

/** What the Ledger says, from the Live view, the page's own query, and now (epoch seconds). */
export function ledgerView(live: Live, query: PageQuery, now: number, zone?: string): LedgerView {
  const usage = usageView(live, zone);
  if ('unreadable' in live.status) return { status: { kind: 'no-status', message: NO_STATUS[live.status.unreadable] }, usage };
  const items = (live.pool?.slots ?? []).map((slot) => slotItem(live, slot, query));
  const settings = query.settings();
  return {
    usage,
    status: {
      kind: 'status',
      headline: headline(live),
      slots: { items, width: slotWidth(items) },
      projects: live.projects.map((project) => projectLine(project, settings, now, zone)),
      running: running(live, query, now, zone),
    },
  };
}

/** The id of the Child the Ledger at `query` has open, when it is one the server takes as plain. */
export function openedChild(query: PageQuery): string | null {
  const opened = query.get('open');
  return opened !== null && isPlain(opened) ? opened : null;
}
