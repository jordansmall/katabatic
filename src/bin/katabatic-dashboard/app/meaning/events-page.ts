// The Events page's meaning: the feed as days of rows with their words, its filters and refusals,
// and the links between pages. Plain values for the Presentation to draw; every time carries
// the exact time behind it.

import type { Entry, EventsPage } from './events.ts';
import type { PageQuery } from './query.ts';
import { isPlain, sentence, type Link, type Phrase } from './sentences.ts';
import { clockMoment, dayHeading, dayNumber, type Moment } from './times.ts';

const PALETTE = 8n;
const FNV_OFFSET = 0xcbf29ce484222325n;
const FNV_PRIME = 0x100000001b3n;

/** FNV-1a over the name's UTF-8 bytes, so a Project's colour depends on its name alone, as it did on the server's old pages. */
export function paletteSlot(name: string): number {
  let hash = FNV_OFFSET;
  for (const byte of new TextEncoder().encode(name)) {
    hash = BigInt.asUintN(64, (hash ^ BigInt(byte)) * FNV_PRIME);
  }
  return Number(hash % PALETTE);
}

export type FilterLink = Link & { current: boolean };
export type Filters = {
  /** The accessible name of the filter nav. */
  label: string;
  /** All, then a link per Project. */
  projects: FilterLink[];
  /** The kind being filtered, with the link that clears only it. */
  kind: { text: string; clear: Link } | null;
  routine: Link;
};

/**
 * The page's own query with the values the page ignored left out, so no link carries one: a
 * `project` or `kind` the answer's filter does not echo is not one the feed knows.
 */
export function linkedQuery(page: EventsPage, query: PageQuery): PageQuery {
  const asked = (name: string): string | null => {
    const value = query.get(name);
    return value === '' ? null : value;
  };
  let linked = query;
  if (asked('project') !== page.filter.project) linked = linked.without('project');
  if (asked('kind') !== page.filter.kind) linked = linked.without('kind');
  return linked;
}

/** `query` without the cursor and the depth a feed of older events was loaded to: a link that changes the feed starts it over from the newest. */
const startedOver = (query: PageQuery): PageQuery => query.without('before').without('through');

/** The filter links of the feed, built on `query` (already free of ignored values). */
export function filterLinks(page: EventsPage, query: PageQuery): Filters {
  // A changed filter starts the feed over from its newest row.
  const href = (name: string, value: string | null): string => `/events${startedOver(query).with(name, value)}`;
  const { filter } = page;
  return {
    label: 'Filter events',
    projects: [
      { text: 'All', href: href('project', null), current: filter.project === null },
      ...page.projects
        .filter(isPlain)
        .map((name) => ({ text: name, href: href('project', name), current: filter.project === name })),
    ],
    kind:
      filter.kind === null
        ? null
        : { text: `Kind ${filter.kind}`, clear: { text: 'clear kind', href: href('kind', null) } },
    routine: filter.routine
      ? { text: 'hide routine', href: href('routine', null) }
      : { text: 'show routine', href: href('routine', '1') },
  };
}

/** What a feed with no rows says; its filters stay, but not for a State root with no events at all. */
export type EmptyFeed = { text: string; link: Link | null; filters: Filters | null };

/** `null` when the feed has rows. `query` is the page's own. */
export function emptyFeed(page: EventsPage, query: PageQuery): EmptyFeed | null {
  if (page.events.length > 0) return null;
  const linked = linkedQuery(page, query);
  const filters = filterLinks(page, linked);
  if (page.before !== null) {
    return { text: 'No older events.', link: { text: 'Newest', href: `/events${startedOver(linked).with('before', null)}` }, filters };
  }
  if (!page.readAny && page.filter.project === null && page.filter.kind === null) {
    return { text: 'No events yet in this State root.', link: null, filters: null };
  }
  return {
    text: 'No events match.',
    link: { text: 'Clear the filters', href: `/events${linked.settings()}` },
    filters,
  };
}

/** What an event of the host itself, which has no Project, is shown under. */
export const HOST = 'host';

export type Tone = 'success' | 'neutral' | 'failure';

export type EventRow = {
  type: 'event';
  id: string;
  /** `null` for a line this build does not understand, which is not read for a time. */
  time: Moment | null;
  /** `null` for an event of the host itself, which has no Project. */
  project: { name: string; colour: number } | null;
  slot: string | null;
  /** Set for a Child that ended. */
  tone: Tone | null;
  sentence: Phrase;
  /** Every field the line carries but those above, as text: the event first, then by name (the order written is not kept). */
  details: Detail[];
  /** The line as written, for one whose fields could not be listed. */
  line: string | null;
};
/** A line that is not drawn from its fields: why, and the line as written. */
export type RawRow = { type: 'raw'; id: string; why: string; line: string };
export type Detail = { key: string; value: string; href?: string };
export type Row = EventRow | RawRow;
export type Day = {
  /** Stable while the day is on show, as its heading is not: "Today" becomes "Yesterday". Unique among the days of a feed. */
  key: string;
  heading: string;
  rows: Row[];
};

type Placed = { row: Row; at: number | null; stored: string | null };

const isoDate = (seconds: number): string => new Date(seconds * 1000).toISOString().slice(0, 10);

/** The UTC date an undated line was written, from its id: a UUIDv7 starts with the milliseconds of the write. */
const writtenOn = (id: string): string | null =>
  /^[0-9a-f]{8}-[0-9a-f]{4}-7/.test(id) ? isoDate(parseInt(id.slice(0, 8) + id.slice(9, 13), 16) / 1000) : null;

/** A string as itself, anything else as compact JSON, as the server's old page wrote a field. */
const plain = (value: unknown): string => (typeof value === 'string' ? value : JSON.stringify(value));

// The API renames the line's `kind`, and gives these times as epoch seconds.
const RENAMED = ['childKind', 'requestKind'];
const TIMES = ['startedAt', 'reset', 'stampedAt', 'made', 'ends'];

/** A field as the line wrote it: `from` and `to` are times only on `events-lost`, sizes on `pool-resized`. */
function written(event: unknown, key: string, value: unknown): { key: string; value: string } {
  const isTime = TIMES.includes(key) || (event === 'events-lost' && (key === 'from' || key === 'to'));
  if (isTime && typeof value === 'number') {
    return { key, value: new Date(Math.floor(value) * 1000).toISOString().replace('.000Z', 'Z') };
  }
  return { key: RENAMED.includes(key) ? 'kind' : key, value: plain(value) };
}

/** Success is a completed Child or a landed recovery; the reasons for finding nothing to run are neutral. */
const toneOf = (outcome?: string, recover?: string, reason?: string): Tone =>
  outcome === 'complete' || recover === 'landed' ? 'success'
  : reason === 'nothing-to-do' || reason === 'none-dispatchable' || reason === 'nothing-claimed' ? 'neutral'
  : 'failure';

// What the row says of itself elsewhere than in its details.
const COLUMNS = ['schema', 'id', 'at', 'project', 'slot'];

/** A finite time can still be beyond what a `Date` holds; the clock then throws a `RangeError`, and the line is shown as the API gave it. */
function placing(entry: Entry, query: PageQuery, zone: string | undefined): Placed {
  try {
    return place(entry, query, zone);
  } catch (error) {
    if (!(error instanceof RangeError)) throw error;
    const row: RawRow = { type: 'raw', id: entry.id, why: 'A time in this event is out of range.', line: JSON.stringify(entry) };
    return { row, at: null, stored: writtenOn(entry.id) };
  }
}

function place(entry: Entry, query: PageQuery, zone: string | undefined): Placed {
  const kindHref = (kind: string): string => `/events${startedOver(query).with('kind', kind)}`;
  if (entry.kind === 'not-json' || entry.kind === 'not-built-for') {
    const why = sentence(entry).words.join('');
    return { row: { type: 'raw', id: entry.id, why, line: entry.line }, at: null, stored: writtenOn(entry.id) };
  }
  // A line this build does not understand is carried as the API gives it, not read for fields.
  if (entry.kind === 'unknown' || entry.kind === 'unreadable') {
    const { words, line } = sentence(entry);
    // Only the kind is known of such a line, so it is the one detail, linked as a known event's is.
    const details: Detail[] =
      entry.event === null
        ? []
        : [{ key: 'event', value: entry.event, ...(isPlain(entry.event) ? { href: kindHref(entry.event) } : {}) }];
    const row: EventRow = {
      type: 'event', id: entry.id, time: null, project: null, slot: null, tone: null, sentence: words, details, line,
    };
    return { row, at: null, stored: writtenOn(entry.id) };
  }
  const said = sentence(entry, { zone });
  const { kind, ...rest } = entry as Record<string, unknown> & { kind: string };
  const fields: Record<string, unknown> = { event: kind, ...rest };
  const instant = typeof fields.at === 'number' ? fields.at : null;
  const project = fields.project ?? null;
  const word = (name: string): string | undefined => (fields[name] === undefined ? undefined : plain(fields[name]));
  const row: EventRow = {
    type: 'event',
    id: entry.id,
    time: instant === null ? null : clockMoment(instant, zone),
    project: project === null ? null : { name: plain(project), colour: paletteSlot(plain(project)) },
    slot: 'slot' in fields ? `Slot ${plain(fields.slot)}` : null,
    tone: fields.event === 'child-ended' ? toneOf(word('outcome'), word('recover'), word('reason')) : null,
    sentence: said.words,
    details: Object.entries(fields)
      .filter(([key]) => !COLUMNS.includes(key))
      .map(([key, value]) => ({
        ...written(fields.event, key, value),
        ...(key === 'event' && typeof value === 'string' && isPlain(value) ? { href: kindHref(value) } : {}),
      }))
      // `kind` was `childKind` or `requestKind` in the API's name order; the event stays first.
      .sort((a, b) => Number(b.key === 'event') - Number(a.key === 'event') || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0)),
    line: Object.keys(fields).length === 0 ? said.line : null,
  };
  const stored = instant !== null ? isoDate(instant) : writtenOn(entry.id);
  return { row, at: instant, stored };
}

/**
 * The feed as days, each headed relative to `now` (epoch seconds) on the calendar in `zone`.
 * A row with no day of its own takes its neighbour's group, so placing it needs the rows after it.
 */
export function feedDays(page: EventsPage, query: PageQuery, now: number, zone?: string): Day[] {
  const today = dayNumber(now, zone);
  const linked = linkedQuery(page, query);
  const rows = page.events.map((entry) => placing(entry, linked, zone));
  const own = rows.map(({ at }) => (at === null ? undefined : dayNumber(at, zone)));
  // `null` is a day that could not be placed; `undefined` is not placed yet.
  const placed: (number | null)[] = [];
  rows.forEach(({ stored }, at) => {
    const dayOfItsOwn = own[at];
    if (dayOfItsOwn !== undefined) return void placed.push(dayOfItsOwn);
    const sameDay = (other: Placed | undefined): boolean => stored !== null && other?.stored === stored;
    if (at > 0 && sameDay(rows[at - 1])) return void placed.push(placed[at - 1] as number | null);
    // Rows are in write order, so a clock stepping back over midnight can split one stored date
    // into runs: only the run right after this row is searched.
    let next: number | undefined;
    for (let after = at + 1; after < rows.length && sameDay(rows[after]); after++) {
      next = own[after];
      if (next !== undefined) break;
    }
    placed.push(next ?? (stored === null ? null : dayNumber(Date.parse(stored) / 1000, 'UTC')));
  });
  const days: Day[] = [];
  rows.forEach(({ row }, at) => {
    const day = placed[at] as number | null;
    if (days.length === 0 || day !== placed[at - 1]) {
      const date = day === null ? 'unknown' : isoDate(day * 86400);
      const seen = days.filter((earlier) => earlier.key.split('#')[0] === date).length;
      days.push({ key: seen === 0 ? date : `${date}#${seen + 1}`, heading: dayHeading(day, today), rows: [] });
    }
    days[days.length - 1]?.rows.push(row);
  });
  return days;
}

/** The event that the address should run `through` once `older` is on show: the last event it lists with a plain id, `null` when none. */
export function nextThrough(older: EventsPage): string | null {
  return older.events.flatMap((entry) => (isPlain(entry.id) ? [entry.id] : [])).at(-1) ?? null;
}

/**
 * Whether the page just loaded leaves another older page to load. `older` alone is not enough: with `through`
 * the page runs to the cap and still sets it, so the cap ends the loading.
 */
export function mayLoadOlder(page: EventsPage): boolean {
  return page.older !== null && !page.capped && nextThrough(page) !== null;
}

const cappedSentence = (page: EventsPage): string => `Events shows at most ${page.cap} events at once.`;

/** What one older-events load did, for a polite announcement: how many events it added, then why no more will load. */
export function olderLoaded(added: number, page: EventsPage, exhausted = false): string {
  const count = added === 0 ? null : `Loaded ${added} older ${added === 1 ? 'event' : 'events'}.`;
  const end = page.capped ? cappedSentence(page) : page.older === null || exhausted ? 'No older events.' : null;
  return [count, end].filter((part) => part !== null).join(' ');
}

export type EventsView = {
  filters: Filters | null;
  /** What a feed with no rows says; `null` when it has rows. */
  empty: EmptyFeed | null;
  days: Day[];
  /** Said when the answer stopped at its cap. */
  capped: string | null;
  /** Said at the end of the feed. */
  noOlder: string | null;
  /** The event to load older ones beneath, `null` when none may load. */
  loadBelow: string | null;
};

/** Everything the Events page says, from the answer, the page's own query, and now (epoch seconds). */
export function eventsView(page: EventsPage, query: PageQuery, now: number, zone?: string): EventsView {
  const empty = emptyFeed(page, query);
  if (empty !== null) return { filters: empty.filters, empty, days: [], capped: null, noOlder: null, loadBelow: null };
  return {
    filters: filterLinks(page, linkedQuery(page, query)),
    empty: null,
    days: feedDays(page, query, now, zone),
    capped: page.capped ? cappedSentence(page) : null,
    noOlder: page.older === null ? 'No older events.' : null,
    loadBelow: mayLoadOlder(page) ? nextThrough(page) : null,
  };
}
