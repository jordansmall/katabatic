// The History's meaning: the finished Children and the Projects' own events among them
// (`GET /api/v0/history`), and every word the Ledger's History says of them, as plain values
// for the Presentation to draw. The fixtures tests/fixtures/dashboard-api/history*.json are
// written by the Rust tests from the same structs.

import { outcomeText, result, TONES, word, wordText, type Tone } from './child.ts';
import { array, boolean, decodeWith, nullable, number, object, record, string, tagged, type Decoded } from './decode.ts';
import { decodeEntry } from './events.ts';
import { ledgerWithoutChild, type PageQuery } from './query.ts';
import { paletteSlot } from './events-page.ts';
import { isPlain, sentence, type Link, type Phrase } from './sentences.ts';
import { clockMoment, dayHeading, dayNumber, MONTHS, type Moment } from './times.ts';
import { repositoryOf } from './tracker.ts';
import { compactDuration } from '../wording.ts';

const history = object({
  rows: array(
    tagged('row', {
      child: {
        id: nullable(string),
        project: string,
        number,
        kind: nullable(word),
        issue: nullable(string),
        source: nullable(string),
        note: nullable(string),
        started: nullable(number),
        ended: nullable(number),
        duration: nullable(number),
        result,
        settleReason: nullable(string),
        mergedLater: boolean,
        pr: nullable(number),
      },
      event: { at: nullable(number), event: decodeEntry },
    }),
  ),
  filter: object({ project: nullable(string), failed: boolean }),
  projects: array(string),
  trackers: record(object({ name: string, scope: string })),
  size: number,
  through: nullable(string),
  older: nullable(string),
  paged: boolean,
  capped: boolean,
  cap: number,
});
export type History = Decoded<typeof history>;

export const decodeHistory = (json: unknown): History => decodeWith(history, json);

type ChildEntry = Extract<History['rows'][number], { row: 'child' }>;

/** The word's colour in the outcome cell; `null` leaves the cell as the row's own tone has it. */
export type Settle = 'success' | 'warning' | 'muted' | 'neutral';

export type ChildRow = {
  type: 'child';
  /** `null` for a Child the Events database keys by no identity. */
  id: string | null;
  tone: Tone;
  project: { name: string; colour: number };
  /** When it ended; `moment` is none when no end reads. `started` is for the title behind it. */
  time: { text: string; moment: Moment | null; started: string | null };
  work: {
    /** A security Child's source where it has no issue, else `no claim`. */
    issue: { text: string; href: string | null };
    kind: string | null;
    /** The settled record's note, only for a security Child (one with a source); `null` for every other row. */
    note: string | null;
    /** The link that opens the Child's logs on the Ledger, or closes them while `shown`; none when its id cannot be linked. */
    log: { text: string; href: string; shown: boolean } | null;
  };
  outcome: { text: string; settle: Settle | null; title: string | null };
  /** How long it ran, and its share of the longest run shown. */
  run: { text: string; percent: number } | null;
  pr: { text: string; number: number; href: string | null } | null;
};
/** One of a Project's own events, worded as the Events page words it. */
export type EventRow = { type: 'event'; id: string; time: Moment | null; project: { name: string; colour: number }; sentence: Phrase };
export type HistoryRow = ChildRow | EventRow;
export type HistoryDay = {
  /** Stable while the day is on show, as its heading is not: "Today" becomes "Yesterday". Unique among the days. */
  key: string;
  heading: string;
  rows: HistoryRow[];
};

export type FilterLink = Link & { current: boolean };
export type HistoryFilters = {
  events: Link;
  /** All, then a link per Project. */
  projects: FilterLink[];
  failed: FilterLink;
};

/** What a History with no rows says; `link` is for a page past the oldest. */
export type EmptyHistory = { text: string; link: Link | null };

export type HistoryView = {
  filters: HistoryFilters;
  empty: EmptyHistory | null;
  days: HistoryDay[];
  /** Said when the answer stopped at its cap. */
  capped: string | null;
  /** Said at the end of History, when no Child is older than the last one shown. */
  noOlder: string | null;
  /** The last Child shown while an older page may still be loaded beneath it, else `null`; it changes with each load. */
  loadBelow: string | null;
};

const VERDICTS: Record<string, Settle> = { recommend: 'success', unclear: 'warning', reject: 'muted' };

const isComplete = (child: ChildEntry): boolean => child.result.outcome?.case === 'known' && child.result.outcome.word === 'complete';

/** What became of a completed Child's pull request, from the reason its settle gave; none for a reason this build has no label for. */
function settleLabel(child: ChildEntry): { text: string; settle: Settle } | null {
  if (!isComplete(child)) return null;
  switch (child.settleReason) {
    case 'merged':
      return { text: 'merged', settle: 'success' };
    case 'auto-merge-enqueued':
      return { text: 'auto-merge queued', settle: 'warning' };
    case 'manual':
    case 'merge-guard-hit':
    case 'merge-guard-check-error':
    case 'tuning-provenance':
    case 'merge-blocked':
      return child.mergedLater ? { text: 'merged later', settle: 'success' } : { text: 'left open', settle: 'warning' };
    default:
      return null;
  }
}

/**
 * A research Child's verdict word, coloured, else for a row with a pull request the settle label
 * with the reason, as written, in its title. The settle colour is the word's own: the row's tone
 * stays success for a pull request left open, so `failures only` keeps it.
 */
function outcomeOf(child: ChildEntry): ChildRow['outcome'] {
  const text = outcomeText(child.result);
  if (child.result.verdict !== null) return { text, settle: VERDICTS[text] ?? 'neutral', title: 'verdict' };
  if (child.pr === null) return { text, settle: null, title: null };
  const title = isComplete(child) ? child.settleReason : null;
  const label = settleLabel(child);
  return label === null ? { text, settle: null, title } : { text: label.text, settle: label.settle, title };
}

/** The end time, with the start behind it: its day and month too when the Child began on an earlier day than it ended. */
function timeOf(child: ChildEntry, zone: string | undefined): ChildRow['time'] {
  const moment = child.ended === null ? null : clockMoment(child.ended, zone);
  if (child.started === null) return { text: moment?.text ?? 'unknown', moment, started: null };
  const start = clockMoment(child.started, zone);
  const sameDay = child.ended !== null && dayNumber(child.ended, zone) === dayNumber(child.started, zone);
  const day = new Date(dayNumber(child.started, zone) * 86400 * 1000);
  const when = sameDay ? start.text : `${day.getUTCDate()} ${MONTHS[day.getUTCMonth()]?.slice(0, 3)} ${start.text}`;
  return { text: moment?.text ?? 'unknown', moment, started: `started ${when}` };
}

function childRow(child: ChildEntry, page: History, longest: number, zone: string | undefined, log: ChildRow['work']['log']): ChildRow {
  const repository = repositoryOf(page.trackers[child.project]);
  const issue = child.issue;
  const linkable = repository !== null && issue !== null && /^[0-9]+$/.test(issue);
  return {
    type: 'child',
    id: child.id,
    tone: TONES[child.result.went],
    project: { name: child.project, colour: paletteSlot(child.project) },
    time: timeOf(child, zone),
    work: {
      issue: issue === null ? { text: child.source ?? 'no claim', href: null } : { text: `#${issue}`, href: linkable ? `${repository}/issues/${issue}` : null },
      kind: child.kind === null ? null : wordText(child.kind),
      note: child.source === null ? null : child.note,
      log,
    },
    outcome: outcomeOf(child),
    run: child.duration === null ? null : { text: compactDuration(child.duration), percent: longest > 0 ? Math.floor((child.duration * 100) / longest) : 0 },
    pr:
      child.pr === null
        ? null
        : repository === null
          ? { text: `PR #${child.pr}`, number: child.pr, href: null }
          : { text: 'PR', number: child.pr, href: `${repository}/pull/${child.pr}` },
  };
}

/** The Project an event is under: its own, or for a Request the one it targets. None, as for a line too little is known of, draws no row. */
function eventRow(row: Extract<History['rows'][number], { row: 'event' }>, zone: string | undefined): EventRow | null {
  const { event } = row;
  if (event.kind === 'not-json' || event.kind === 'not-built-for') return null;
  const fields: Record<string, unknown> = event;
  const named = [fields.project, fields.target].find((name) => typeof name === 'string');
  if (typeof named !== 'string') return null;
  return {
    type: 'event',
    id: event.id,
    time: row.at === null ? null : clockMoment(row.at, zone),
    project: { name: named, colour: paletteSlot(named) },
    // The Child is a page of its own, but this is the Project's line.
    sentence: sentence(event, { zone, linkChild: false }).words,
  };
}

const isoDate = (day: number): string => new Date(day * 86400 * 1000).toISOString().slice(0, 10);

/** Rows are newest first, so a day's rows are contiguous; a row with no time files under `Unknown day`. */
function daysOf(placed: Array<{ at: number | null; row: HistoryRow }>, now: number, zone: string | undefined): HistoryDay[] {
  const today = dayNumber(now, zone);
  const days: HistoryDay[] = [];
  let current: number | null | undefined;
  for (const { at, row } of placed) {
    const day = at === null ? null : dayNumber(at, zone);
    if (days.length === 0 || day !== current) {
      const date = day === null ? 'unknown' : isoDate(day);
      const seen = days.filter((earlier) => earlier.key.split('#')[0] === date).length;
      days.push({ key: seen === 0 ? date : `${date}#${seen + 1}`, heading: dayHeading(day, today), rows: [] });
      current = day;
    }
    days[days.length - 1]?.rows.push(row);
  }
  return days;
}

/** The filter row's links, each of which sets or drops one filter and keeps every other parameter of the page. */
function filtersOf(page: History, query: PageQuery): HistoryFilters {
  // A changed filter starts History over from its newest row.
  const href = (name: string, value: string | null): string => `/${query.without('before').with(name, value)}`;
  const { filter } = page;
  return {
    events: { text: 'All events', href: '/events' },
    // A name that is not plain would have to be percent-encoded, which the query never undoes.
    projects: [
      { text: 'All', href: href('project', null), current: filter.project === null },
      ...page.projects.filter(isPlain).map((name) => ({ text: name, href: href('project', name), current: filter.project === name })),
    ],
    failed: { text: 'failures only', href: href('failed', filter.failed ? null : '1'), current: filter.failed },
  };
}

function emptyOf(page: History, query: PageQuery): EmptyHistory {
  if (page.paged) return { text: 'No older Child.', link: { text: 'Newest', href: `/${query.with('before', null)}` } };
  return { text: page.filter.project === null && !page.filter.failed ? 'No Child has finished yet.' : 'No finished Child matches.', link: null };
}

/** The link that opens or closes `id`'s logs on the Ledger, for a History row or a Running card; `shown` is for the one place whose logs are drawn. */
export function childLogLink(id: string | null, query: PageQuery, shown: boolean): ChildRow['work']['log'] {
  if (id === null || !isPlain(id)) return null;
  if (shown) return { text: 'Close Child log', href: ledgerWithoutChild(query), shown: true };
  return { text: 'Open Child log', href: `/${query.without('tab').with('open', id)}`, shown: false };
}

/**
 * Everything the History says, from the answer, the page's own query, and now (epoch seconds).
 * `onCard` is whether a Running card already draws the open Child's logs, which are then drawn in no row.
 */
export function historyView(page: History, query: PageQuery, now: number, zone?: string, onCard = false): HistoryView {
  const raw = query.get('open');
  const opened = raw !== null && isPlain(raw) ? raw : null;
  // The logs are one panel and `tab` is shared, so only the first row for the open Child draws them.
  let claimed = onCard;
  const longest = Math.max(0, ...page.rows.flatMap((row) => (row.row === 'child' && row.duration !== null ? [row.duration] : [])));
  const placed = page.rows.flatMap((row) => {
    const claims = row.row === 'child' && !claimed && row.id !== null && row.id === opened;
    claimed ||= claims;
    const shown = row.row === 'child' ? childRow(row, page, longest, zone, childLogLink(row.id, query, claims)) : eventRow(row, zone);
    return shown === null ? [] : [{ at: row.row === 'child' ? row.ended : row.at, row: shown }];
  });
  return {
    filters: filtersOf(page, query),
    empty: placed.length === 0 ? emptyOf(page, query) : null,
    days: daysOf(placed, now, zone),
    capped: page.capped ? cappedSentence(page) : null,
    noOlder: page.older === null && page.rows.some((row) => row.row === 'child') ? 'No older Child.' : null,
    loadBelow: mayLoadOlder(page) ? nextThrough(page) : null,
  };
}

/** The Child that the address should run `through` once `older` is on show: the last Child it lists with a plain id, `null` when none. */
export function nextThrough(older: History): string | null {
  return older.rows.flatMap((row) => (row.row === 'child' && row.id !== null && isPlain(row.id) ? [row.id] : [])).at(-1) ?? null;
}

/**
 * Whether the page just loaded leaves another older page to load. `older` alone is not enough: with `through`
 * the page runs to the cap and still sets it, so the cap ends the loading.
 */
export function mayLoadOlder(page: History): boolean {
  return page.older !== null && !page.capped && nextThrough(page) !== null;
}

const cappedSentence = (page: History): string => `History shows at most ${page.cap} Children at once.`;

/** What one older-History load did, for a polite announcement: how many Children it added, then why no more will load. */
export function olderLoaded(added: number, page: History, exhausted = false): string {
  const count = added === 0 ? null : `Loaded ${added} older ${added === 1 ? 'Child' : 'Children'}.`;
  const end = page.capped ? cappedSentence(page) : page.older === null || exhausted ? 'No older Child.' : null;
  return [count, end].filter((part) => part !== null).join(' ');
}
