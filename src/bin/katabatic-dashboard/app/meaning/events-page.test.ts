import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Entry, EventsPage } from './events.ts';
import {
  emptyFeed,
  eventsView,
  feedDays,
  filterLinks,
  HOST,
  linkedQuery,
  mayLoadOlder,
  nextThrough,
  olderLoaded,
  paletteSlot,
} from './events-page.ts';
import { parseQuery } from './query.ts';
import type { Day, EventRow, Row } from './events-page.ts';

test('a Project keeps the colour slot the server page gave it: FNV-1a of its name, by eight', () => {
  // The values are the Rust palette_slot's, so a Project is the same colour on every page.
  const cases: [string, number][] = [['alpha', 3], ['beta', 7], ['demo', 6], ['a', 4], ['', 5], ['5', 0], ['zeta-9', 5], ['naïve', 3]];
  for (const [name, slot] of cases) assert.equal(paletteSlot(name), slot, name);
});

const feed = (over: Partial<EventsPage> = {}): EventsPage => ({
  events: [],
  filter: { project: null, kind: null, routine: false },
  size: 100,
  before: null,
  through: null,
  older: null,
  capped: false,
  cap: 1000,
  projects: [],
  readAny: true,
  ...over,
});

test('the filters link All and each plain Project, mark the current one, and keep the other parameters', () => {
  const links = filterLinks(feed({ projects: ['alpha', 'beta', 'gamma'] }), parseQuery('?look=nord&theme=dark&tz=60'));
  assert.equal(links.label, 'Filter events');
  assert.deepEqual(links.projects, [
    { text: 'All', href: '/events?look=nord&theme=dark', current: true },
    { text: 'alpha', href: '/events?look=nord&theme=dark&project=alpha', current: false },
    { text: 'beta', href: '/events?look=nord&theme=dark&project=beta', current: false },
    { text: 'gamma', href: '/events?look=nord&theme=dark&project=gamma', current: false },
  ]);

  const filtered = filterLinks(
    feed({ projects: ['alpha', 'beta'], filter: { project: 'beta', kind: null, routine: false } }),
    parseQuery('?project=beta'),
  );
  assert.deepEqual(filtered.projects.map((link) => [link.text, link.href, link.current]), [
    ['All', '/events', false],
    ['alpha', '/events?project=alpha', false],
    ['beta', '/events?project=beta', true],
  ]);
});

test('a Project whose name would need percent-encoding gets no link', () => {
  const links = filterLinks(feed({ projects: ['a b', '<i>', 'ok', ''] }), parseQuery(''));
  assert.deepEqual(links.projects.map((link) => link.text), ['All', 'ok']);
});

test('the current kind is shown with a link that clears only it, and the routine toggle keeps the rest', () => {
  const search = '?look=nord&theme=dark&kind=child-started&project=beta&routine=1';
  const page = feed({ projects: ['beta'], filter: { project: 'beta', kind: 'child-started', routine: true } });
  const links = filterLinks(page, parseQuery(search));
  assert.deepEqual(links.kind, {
    text: 'Kind child-started',
    clear: { text: 'clear kind', href: '/events?look=nord&theme=dark&project=beta&routine=1' },
  });
  assert.deepEqual(links.routine, { text: 'hide routine', href: '/events?look=nord&theme=dark&kind=child-started&project=beta' });
  assert.equal(filterLinks(feed(), parseQuery('')).kind, null);

  const hidden = filterLinks(feed({ filter: { project: 'beta', kind: null, routine: false } }), parseQuery('?look=nord&project=beta'));
  assert.deepEqual(hidden.routine, { text: 'show routine', href: '/events?look=nord&project=beta&routine=1' });
});

test('a changed filter starts the feed over: its links drop before and through, and keep size', () => {
  const links = filterLinks(feed({ projects: ['a'], before: 'x' }), parseQuery('?size=10&before=x&through=y'));
  assert.deepEqual(
    [...links.projects, links.routine].map((link) => link.href),
    ['/events?size=10', '/events?size=10&project=a', '/events?size=10&routine=1'],
  );
});

test('an ignored value is dropped from every link', () => {
  const page = feed({ projects: ['a'] });
  for (const ignored of ['project=nosuch', 'kind=nosuch', 'project=nosuch&kind=nosuch']) {
    const query = linkedQuery(page, parseQuery(`${ignored}&look=nord`));
    assert.deepEqual(query.segments, ['look=nord'], ignored);
    const links = filterLinks(page, query);
    assert.equal(JSON.stringify(links).includes('nosuch'), false, ignored);
  }
  // Values the page does understand stay; an empty one is absent, not ignored.
  const known = feed({ filter: { project: 'a', kind: null, routine: false } });
  assert.deepEqual(linkedQuery(known, parseQuery('project=a&kind=')).segments, ['project=a', 'kind=']);
});

test('a feed with nothing in it says no events yet, with no filters', () => {
  const refusal = emptyFeed(feed({ readAny: false }), parseQuery('?look=nord'));
  assert.deepEqual(refusal, { text: 'No events yet in this State root.', link: null, filters: null });
  // Only the routine toggle: it does not make an empty root a filtered feed.
  assert.equal(emptyFeed(feed({ readAny: false, filter: { project: null, kind: null, routine: true } }), parseQuery('?routine=1'))?.filters, null);
});

test('a feed whose rows the filters hide says no events match, and links to the unfiltered page', () => {
  const page = feed({ projects: ['alpha'], filter: { project: 'alpha', kind: 'x', routine: true } });
  const refusal = emptyFeed(page, parseQuery('?look=nord&theme=dark&tz=60&project=alpha&kind=x&routine=1&size=5&live=off'));
  assert.equal(refusal?.text, 'No events match.');
  assert.deepEqual(refusal?.link, { text: 'Clear the filters', href: '/events?look=nord&theme=dark&live=off' });
  assert.equal(refusal?.filters?.projects.some((link) => link.text === 'alpha' && link.current), true);
  // The old page's tests say a root of only routine events is no match, not none yet.
  const routine = emptyFeed(feed({ readAny: true }), parseQuery(''));
  assert.equal(routine?.text, 'No events match.');
  assert.deepEqual(routine?.link, { text: 'Clear the filters', href: '/events' });
});

test('a cursor with nothing older says so and links to the newest page, keeping the rest', () => {
  const page = feed({ before: 'b', readAny: true });
  const refusal = emptyFeed(page, parseQuery('?before=01945f2c-0000-7000-8000-000000000001&through=01945f2c-0000-7000-8000-000000000002&theme=dark'));
  assert.equal(refusal?.text, 'No older events.');
  assert.deepEqual(refusal?.link, { text: 'Newest', href: '/events?theme=dark' });
  assert.ok(refusal?.filters !== null);
  assert.equal(emptyFeed(feed({ events: [{} as never] }), parseQuery('')), null);
});

const at = (iso: string): number => Date.parse(iso) / 1000;
let counter = 0;
// An id as the writer mints them: a UUIDv7 whose first 48 bits are the milliseconds of the write.
const idAt = (iso: string): string =>
  `${Date.parse(iso).toString(16).padStart(12, '0').replace(/^(.{8})/, '$1-')}-7000-8000-${(++counter).toString(16).padStart(12, '0')}`;
const stopping = (iso: string): Entry => ({ kind: 'stopping', id: idAt(iso), at: at(iso) });
const headings = (days: Day[]): string[] => days.map((day) => day.heading);

test('the days of the feed are headed relative to now, newest first, in the zone', () => {
  const entries = [
    stopping('2026-12-23T00:00:20Z'),
    stopping('2026-12-23T00:00:00Z'),
    stopping('2026-12-22T23:59:59Z'),
    stopping('2026-12-21T09:30:00Z'),
  ];
  const now = at('2026-12-23T00:00:30Z');
  const days = feedDays(feed({ events: entries }), parseQuery(''), now, 'UTC');
  assert.deepEqual(headings(days), ['Today', 'Yesterday', 'Monday 21 December']);
  assert.deepEqual(days.map((day) => day.rows.length), [2, 1, 1]);
});

test('the same rows are other days in another zone', () => {
  const entries = [stopping('2026-01-02T23:30:00Z')];
  const page = feed({ events: entries });
  const now = at('2026-06-01T00:00:00Z');
  assert.deepEqual(headings(feedDays(page, parseQuery(''), now, 'UTC')), ['Friday 2 January']);
  assert.deepEqual(headings(feedDays(page, parseQuery(''), now, 'Europe/Berlin')), ['Saturday 3 January']);
});

const torn = (iso: string): Entry => ({ kind: 'not-json', id: idAt(iso), line: '{"at":' });

test('a row with no day of its own takes the group of its neighbour from the same stored date', () => {
  const now = at('2026-12-23T12:00:00Z');
  const group = (entries: Entry[], zone = 'UTC') =>
    feedDays(feed({ events: entries }), parseQuery(''), now, zone).map((day) => [day.heading, day.rows.length]);
  // Newest first: a torn line before a dated row joins the row after it...
  assert.deepEqual(group([torn('2026-12-22T10:00:00Z'), stopping('2026-12-22T09:00:00Z')]), [['Yesterday', 2]]);
  // ...and one after it joins the row before it.
  assert.deepEqual(group([stopping('2026-12-22T09:00:00Z'), torn('2026-12-22T08:00:00Z')]), [['Yesterday', 2]]);
  // A neighbour's group is the one in the reader's zone, not the stored UTC date.
  assert.deepEqual(group([torn('2026-12-22T23:40:00Z'), stopping('2026-12-22T23:30:00Z')], 'Europe/Berlin'), [['Today', 2]]);
  // Alone on its stored date it heads a group of its own, by that date.
  assert.deepEqual(group([stopping('2026-12-23T01:00:00Z'), torn('2026-12-20T10:00:00Z')]), [
    ['Today', 1],
    ['Sunday 20 December', 1],
  ]);
  // Only the run right next to it counts: another date between is not searched past.
  assert.deepEqual(group([torn('2026-12-22T10:00:00Z'), stopping('2026-12-23T01:00:00Z'), stopping('2026-12-22T09:00:00Z')]), [
    ['Yesterday', 1],
    ['Today', 1],
    ['Yesterday', 1],
  ]);
  assert.deepEqual(group([{ kind: 'not-json', id: 'not-an-id', line: '' }]), [['Unknown day', 1]]);
});

const NOW = at('2026-01-03T12:00:00Z');
const rowsOf = (entries: Entry[], search = '', zone = 'UTC'): Row[] =>
  feedDays(feed({ events: entries }), parseQuery(search), NOW, zone).flatMap((day) => day.rows);
const eventRow = (entry: Entry, search = '', zone = 'UTC'): EventRow => {
  const row = rowsOf([entry], search, zone)[0];
  assert.equal(row?.type, 'event');
  return row as EventRow;
};
// An entry as the API writes it, for a kind whose fields the test does not care about.
const written = (fields: Record<string, unknown>): Entry => ({ id: idAt('2026-01-03T01:00:00Z'), at: at('2026-01-03T01:00:00Z'), ...fields }) as Entry;

test('a row shows its clock time in the zone with the exact time behind it', () => {
  const entry = written({ kind: 'stopping', at: at('2026-01-03T13:45:09Z') });
  assert.deepEqual(eventRow(entry).time, { text: '13:45', exact: '2026-01-03 13:45:09 UTC', iso: '2026-01-03T13:45:09Z' });
  assert.equal(eventRow(entry, '', 'Asia/Tokyo').time?.text, '22:45');
});

test('a row shows its Project by name in the colour the name has, and a hostless one says host', () => {
  const demo = eventRow(written({ kind: 'sweep-failed', project: 'demo' }));
  assert.deepEqual(demo.project, { name: 'demo', colour: 6 });
  assert.equal(eventRow(written({ kind: 'sweep-failed', project: 'demo' })).project?.colour, demo.project?.colour);
  assert.equal(eventRow(written({ kind: 'stopping' })).project, null);
});

test('a row names its Slot when the event has one', () => {
  assert.equal(eventRow(written({ kind: 'turn-expired', project: 'a', slot: 1, child: 7 })).slot, 'Slot 1');
  assert.equal(eventRow(written({ kind: 'stopping' })).slot, null);
});

test('a child that ended is toned by how it went', () => {
  const ended = (fields: Record<string, unknown>) =>
    eventRow(written({ kind: 'child-ended', project: 'a', slot: 0, child: 1, exit: 'x', childLog: 'l', passLogs: [], stoppedOnRequest: false, ...fields })).tone;
  const cases: [Record<string, unknown>, string][] = [
    [{ outcome: 'complete' }, 'success'],
    [{ recover: 'landed' }, 'success'],
    [{ outcome: 'failed', recover: 'landed' }, 'success'],
    [{ reason: 'nothing-to-do' }, 'neutral'],
    [{ reason: 'none-dispatchable' }, 'neutral'],
    [{ reason: 'nothing-claimed' }, 'neutral'],
    [{ outcome: 'failed' }, 'failure'],
    [{ outcome: 'recoverable', reason: 'failed' }, 'failure'],
    [{ outcome: 'from-a-newer-build' }, 'failure'],
    [{}, 'failure'],
  ];
  for (const [fields, tone] of cases) assert.equal(ended(fields), tone, JSON.stringify(fields));
  assert.equal(eventRow(written({ kind: 'stopping' })).tone, null);
});

test('a row lists every other field in its details, the event linked to its kind filter', () => {
  const entry = written({
    kind: 'child-not-started', project: 'demo', slot: 1, child: 7, childKind: 'work', why: 'a <b>b</b> & c',
    depth: { layers: 3 }, passLogs: ['a', 'b'],
  });
  const page = feed({ events: [entry], filter: { project: 'demo', kind: null, routine: false } });
  const [row] = feedDays(page, parseQuery('?look=nord&project=demo'), NOW, 'UTC')[0]?.rows ?? [];
  assert.deepEqual((row as EventRow).details, [
    { key: 'event', value: 'child-not-started', href: '/events?look=nord&project=demo&kind=child-not-started' },
    { key: 'child', value: '7' },
    { key: 'depth', value: '{"layers":3}' },
    { key: 'kind', value: 'work' },
    { key: 'passLogs', value: '["a","b"]' },
    { key: 'why', value: 'a <b>b</b> & c' },
  ]);
});

test('a row words its times as RFC 3339 and its kind under the line\'s own name', () => {
  const detailsOf = (fields: Record<string, unknown>) => eventRow(written(fields)).details.slice(1);
  assert.deepEqual(detailsOf({ kind: 'paused', ends: 1767430800 }), [{ key: 'ends', value: '2026-01-03T09:00:00Z' }]);
  assert.deepEqual(detailsOf({ kind: 'events-lost', from: 1767430800, to: 1767434400 }), [
    { key: 'from', value: '2026-01-03T09:00:00Z' },
    { key: 'to', value: '2026-01-03T10:00:00Z' },
  ]);
  assert.deepEqual(detailsOf({ kind: 'pool-resized', from: 2, to: 4 }), [
    { key: 'from', value: '2' },
    { key: 'to', value: '4' },
  ]);
  assert.deepEqual(detailsOf({ kind: 'request-accepted', requestKind: 'stop', target: 'demo', origin: { via: 'dashboard' } }), [
    { key: 'kind', value: 'stop' },
    { key: 'origin', value: '{"via":"dashboard"}' },
    { key: 'target', value: 'demo' },
  ]);
});

test('a row in an older page has a kind link that starts the filtered feed over', () => {
  const links = eventRow(written({ kind: 'stopping' }), '?size=10&before=01945f2c-0000-7000-8000-000000000033&through=01945f2c-0000-7000-8000-000000000044').details;
  assert.deepEqual(links, [{ key: 'event', value: 'stopping', href: '/events?size=10&kind=stopping' }]);
});

test('an ignored value is not carried into a row\'s kind link', () => {
  const page = feed({ events: [written({ kind: 'stopping' })] });
  const days = feedDays(page, parseQuery('?project=nosuch&look=nord'), NOW, 'UTC');
  assert.deepEqual((days[0]?.rows[0] as EventRow).details[0]?.href, '/events?look=nord&kind=stopping');
});

// A line this build does not understand is shown as the API gives it, never parsed.
const LINE = '{"schema":1,"at":"2026-01-03T01:00:03Z","event":"sleeping-on-it","project":"demo","slot":1,"note":"a <b>"}';
const misread = (kind: 'unknown' | 'unreadable', line: string | null, event: string | null = 'sleeping-on-it'): Entry =>
  ({ kind, id: idAt('2026-01-03T01:00:00Z'), event, line }) as Entry;

test('a line of a kind this build does not know carries its line as written and none of its fields', () => {
  const row = eventRow(misread('unknown', LINE));
  assert.deepEqual(row.sentence, ['sleeping-on-it']);
  assert.equal(row.line, LINE);
  assert.deepEqual([row.time, row.project, row.slot, row.tone], [null, null, null, null]);
});

test('a line of an unknown kind links to the filter of its kind, as the details of the server page did', () => {
  const link = (entry: Entry, search = '?look=nord&before=x') => eventRow(entry, search).details;
  const kind = (value: string) => [{ key: 'event', value, href: `/events?look=nord&kind=${value}` }];
  assert.deepEqual(link(misread('unknown', LINE)), kind('sleeping-on-it'));
  assert.deepEqual(link(misread('unreadable', LINE, 'child-ended')), kind('child-ended'));
  // No kind to filter by, or one that would need percent-encoding: no link, and no details.
  assert.deepEqual(link(misread('unknown', LINE, null)), []);
  assert.deepEqual(link(misread('unreadable', null, null)), []);
  assert.deepEqual(link(misread('unknown', LINE, 'a b')), [{ key: 'event', value: 'a b' }]);
});

test('a line whose fields do not read is shown as written, or as nothing when the API has no line', () => {
  const line = '{"schema":1,"event":"child-ended","outcome":"complete"}';
  const row = eventRow(misread('unreadable', line, 'child-ended'));
  assert.deepEqual(row.sentence, ['child-ended: its fields could not be read']);
  assert.deepEqual([row.line, row.tone, row.project, row.time], [line, null, null, null]);
  assert.equal(eventRow(misread('unreadable', null, null)).line, null);
  assert.deepEqual(eventRow(misread('unknown', LINE, null)).sentence, ['(no kind)']);
});

test('a line that is not JSON is still only carried', () => {
  assert.equal(eventRow(misread('unknown', ' not { json ')).line, ' not { json ');
});

test('a misread line takes the group of its neighbour, or the day its id was minted', () => {
  const now = at('2026-01-03T12:00:00Z');
  const days = (entries: Entry[]) => headings(feedDays(feed({ events: entries }), parseQuery(''), now, 'UTC'));
  const old = { ...misread('unknown', LINE), id: idAt('2026-01-01T10:00:00Z') } as Entry;
  assert.deepEqual(days([misread('unknown', LINE), stopping('2026-01-03T00:30:00Z')]), ['Today']);
  assert.deepEqual(days([old]), ['Thursday 1 January']);
  assert.deepEqual(days([{ ...old, id: 'not-an-id' } as Entry]), ['Unknown day']);
});

test('a line that is shown raw says why, and carries the line as written', () => {
  const rows = rowsOf([
    { kind: 'not-json', id: idAt('2026-01-03T01:00:00Z'), line: '{"at":' },
    { kind: 'not-built-for', id: idAt('2026-01-03T01:00:00Z'), line: '{"schema":2}' },
  ] as Entry[]);
  assert.deepEqual(rows.map((row) => [row.type, (row as { why?: string }).why, (row as { line?: string }).line]), [
    ['raw', 'Shown raw, not interpreted: it is not valid JSON (a write may have been cut short).', '{"at":'],
    ['raw', 'Shown raw, not interpreted: it carries a marker this Dashboard was not built for.', '{"schema":2}'],
  ]);
});

const ID_A = '01945f2c-0000-7000-8000-000000000005';
const ID_B = '01945f2c-0000-7000-8000-000000000004';
const OLDER = '01945f2c-0000-7000-8000-000000000003';
const entryWith = (id: string): Entry => ({ kind: 'stopping', id, at: at('2026-01-03T01:00:00Z') });

test('the next `through` is the last event an older page shows with an id safe for an address', () => {
  assert.equal(nextThrough(feed({ events: [entryWith(ID_A), entryWith(ID_B)] })), ID_B);
  assert.equal(nextThrough(feed({ events: [entryWith(ID_A), entryWith('a b')] })), ID_A);
  assert.equal(nextThrough(feed({ events: [entryWith('a b')] })), null);
  assert.equal(nextThrough(feed()), null);
});

test('another older page may load only while something is older, below the cap, and an event can be named', () => {
  const page = (over: Partial<EventsPage>) => feed({ events: [entryWith(ID_A)], ...over });
  assert.equal(mayLoadOlder(page({ older: OLDER })), true);
  assert.equal(mayLoadOlder(page({ older: null })), false);
  // A `through` page still sets `older` at the cap, but nothing loads past it.
  assert.equal(mayLoadOlder(page({ older: OLDER, capped: true })), false);
  assert.equal(mayLoadOlder(page({ older: OLDER, events: [] })), false);
  assert.equal(mayLoadOlder(page({ older: OLDER, events: [entryWith('a b')] })), false);
});

const shown = (over: Partial<EventsPage> = {}) => feed({ events: [entryWith(ID_A)], older: OLDER, ...over });

test('an older load says how many events it added, and nothing when none and nothing more to say', () => {
  assert.equal(olderLoaded(1, shown()), 'Loaded 1 older event.');
  assert.equal(olderLoaded(3, shown()), 'Loaded 3 older events.');
  assert.equal(olderLoaded(0, shown()), '');
});

test('an older load adds why no more will load: the cap first, else the end, else nothing', () => {
  assert.equal(olderLoaded(2, shown({ capped: true })), 'Loaded 2 older events. Events shows at most 1000 events at once.');
  assert.equal(olderLoaded(0, shown({ capped: true })), 'Events shows at most 1000 events at once.');
  assert.equal(olderLoaded(1, shown({ older: null })), 'Loaded 1 older event. No older events.');
  assert.equal(olderLoaded(0, shown(), true), 'No older events.');
  assert.equal(olderLoaded(1, shown(), true), 'Loaded 1 older event. No older events.');
});

test('the whole page is its filters and days, what ends the feed, or what an empty feed says', () => {
  const page = feed({ events: [stopping('2026-01-03T01:00:00Z')], older: 'x', projects: ['a'] });
  const view = eventsView(page, parseQuery(''), NOW, 'UTC');
  assert.equal(view.empty, null);
  assert.equal(view.filters?.label, 'Filter events');
  assert.deepEqual(headings(view.days), ['Today']);
  assert.equal('older' in view, false, 'the Events page draws no Older link');
  assert.deepEqual([view.capped, view.noOlder], [null, null]);
  const none = eventsView(feed({ readAny: false }), parseQuery(''), NOW, 'UTC');
  assert.deepEqual([none.empty?.text, none.filters, none.days], ['No events yet in this State root.', null, []]);
  assert.deepEqual([none.capped, none.noOlder, none.loadBelow], [null, null, null]);
  const refused = eventsView(feed(), parseQuery(''), NOW, 'UTC');
  assert.equal(refused.empty?.text, 'No events match.');
  assert.ok(refused.filters !== null);
});

test('the feed ends with No older events. at its end and with the cap sentence at the cap, and loads nothing further at either', () => {
  const events = [entryWith(ID_A)];
  const viewOf = (over: Partial<EventsPage>) => eventsView(feed({ events, ...over }), parseQuery(''), NOW, 'UTC');
  const more = viewOf({ older: OLDER });
  assert.deepEqual([more.capped, more.noOlder, more.loadBelow], [null, null, ID_A]);
  const end = viewOf({ older: null });
  assert.deepEqual([end.capped, end.noOlder, end.loadBelow], [null, 'No older events.', null]);
  const cap = viewOf({ older: OLDER, capped: true });
  assert.deepEqual([cap.capped, cap.noOlder, cap.loadBelow], ['Events shows at most 1000 events at once.', null, null]);
});

test('an event of the host itself is shown under the name host', () => {
  assert.equal(HOST, 'host');
});

test('a fractional time in the details is worded to the whole second', () => {
  const detailsOf = (fields: Record<string, unknown>) => eventRow(written(fields)).details.slice(1);
  assert.deepEqual(detailsOf({ kind: 'paused', ends: 1767430800.75 }), [{ key: 'ends', value: '2026-01-03T09:00:00Z' }]);
});

test('a row lists its details by name, its kind among them where its own name sorts', () => {
  const keys = eventRow(written({ kind: 'request-accepted', target: 'demo', requestKind: 'stop', origin: 'x', at2: 1 })).details
    .map((detail) => detail.key);
  assert.deepEqual(keys, ['event', 'at2', 'kind', 'origin', 'target']);
});

test('a line whose time no clock can show is carried as written, not thrown at', () => {
  const entry = written({ kind: 'paused', project: 'demo', ends: 1e15 });
  const days = feedDays(feed({ events: [entry] }), parseQuery(''), NOW, 'UTC');
  const [row] = days[0]?.rows ?? [];
  assert.equal(row?.type, 'raw');
  assert.equal((row as { line: string }).line, JSON.stringify(entry));
  const late = written({ kind: 'stopping', at: 1e15 });
  assert.equal(feedDays(feed({ events: [late] }), parseQuery(''), NOW, 'UTC')[0]?.rows[0]?.type, 'raw');
});

test('a day is keyed by its date, not by its heading, so "Today" turning "Yesterday" keeps the same day', () => {
  const entries = [stopping('2026-12-23T00:00:20Z'), stopping('2026-12-22T23:59:59Z')];
  const page = feed({ events: entries });
  const keys = (now: string) => feedDays(page, parseQuery(''), at(now), 'UTC').map((day) => day.key);
  assert.deepEqual(keys('2026-12-23T12:00:00Z'), ['2026-12-23', '2026-12-22']);
  assert.deepEqual(keys('2026-12-24T00:00:01Z'), ['2026-12-23', '2026-12-22']);
});

test('a day that could not be placed has a key of its own, and a date met twice is told apart', () => {
  const now = at('2026-12-23T12:00:00Z');
  const keys = (entries: Entry[]) => feedDays(feed({ events: entries }), parseQuery(''), now, 'UTC').map((day) => day.key);
  assert.deepEqual(keys([{ ...stopping('2026-12-22T10:00:00Z'), id: 'not-an-id', at: undefined } as unknown as Entry]), ['unknown']);
  // A clock stepping back over midnight splits one date into two runs.
  assert.deepEqual(
    keys([stopping('2026-12-22T10:00:00Z'), stopping('2026-12-21T10:00:00Z'), stopping('2026-12-22T09:00:00Z')]),
    ['2026-12-22', '2026-12-21', '2026-12-22#2'],
  );
});
