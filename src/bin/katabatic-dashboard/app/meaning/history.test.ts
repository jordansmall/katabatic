import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { DecodeError } from './decode.ts';
import { decodeHistory, historyView, mayLoadOlder, nextThrough, olderLoaded } from './history.ts';
import { paletteSlot } from './events-page.ts';
import { parseQuery } from './query.ts';

const fixture = (name: string): any =>
  JSON.parse(readFileSync(new URL(`../../../../../tests/fixtures/dashboard-api/${name}.json`, import.meta.url), 'utf8'));

test('the golden Histories decode', () => {
  const history = decodeHistory(fixture('history'));
  assert.deepEqual(history.rows.map((row) => row.row), ['child', 'event', 'child']);
  assert.deepEqual(history.filter, { project: 'demo', failed: false });
  assert.deepEqual(history.trackers, { demo: { name: 'github', scope: 'owner/repo' } });
  for (const name of ['history.all', 'history.failed', 'history.paged', 'history.empty']) decodeHistory(fixture(name));
  assert.equal(decodeHistory(fixture('history.paged')).paged, true);
});

test('a History with a renamed field, in the page or a row, is rejected by its path', () => {
  const page = fixture('history');
  page.limit = page.cap;
  delete page.cap;
  assert.throws(() => decodeHistory(page), (error) => error instanceof DecodeError && error.path === '$.cap');
  const child = fixture('history');
  child.rows[0].finished = child.rows[0].ended;
  delete child.rows[0].ended;
  assert.throws(() => decodeHistory(child), (error) => error instanceof DecodeError && error.path === '$.rows[0].ended');
  const event = fixture('history');
  delete event.rows[1].at;
  assert.throws(() => decodeHistory(event), (error) => error instanceof DecodeError && error.path === '$.rows[1].at');
  const row = fixture('history');
  row.rows[1].row = 'note';
  assert.throws(() => decodeHistory(row), (error) => error instanceof DecodeError && error.path === '$.rows[1].row');
});

// 2026-12-23T00:00:30Z, as the Rust tests have it.
const T = (iso: string): number => Date.parse(iso) / 1000;
const known = (text: string) => ({ case: 'known', word: text });

const childRow = (over: object = {}): any => ({
  row: 'child',
  id: '01945f2c-0000-7000-8000-0000000000c1',
  project: 'alpha',
  number: 1,
  kind: null,
  issue: null,
  source: null,
  note: null,
  started: null,
  ended: T('2026-12-23T10:10:00Z'),
  duration: null,
  result: { went: 'succeeded', verdict: null, outcome: known('complete'), reason: null },
  settleReason: null,
  mergedLater: false,
  pr: null,
  ...over,
});

const pageOf = (rows: object[], over: object = {}): any => ({ ...fixture('history.empty'), rows, ...over });

const view = (rows: object[], now: string, zone?: string, over: object = {}, search = '') =>
  historyView(decodeHistory(pageOf(rows, over)), parseQuery(search), T(now), zone);

test('rows sit under day headings relative to now', () => {
  const at = (iso: string) => childRow({ ended: T(iso) });
  const shown = view(
    [at('2026-12-23T00:00:00Z'), at('2026-12-22T23:59:59Z'), at('2026-12-21T09:30:00Z')],
    '2026-12-23T00:00:30Z',
    'UTC',
  );
  assert.deepEqual(shown.days.map((day) => day.heading), ['Today', 'Yesterday', 'Monday 21 December']);
  assert.deepEqual(shown.days.map((day) => day.rows.length), [1, 1, 1]);
});

test('a row near midnight moves between today and yesterday with the zone', () => {
  const heading = (zone: string) =>
    view([childRow({ ended: T('2026-12-22T23:45:00Z') })], '2026-12-23T00:30:00Z', zone).days[0]?.heading;
  assert.equal(heading('UTC'), 'Yesterday');
  assert.equal(heading('Europe/Paris'), 'Today');
});

test('a row whose end does not read is filed under Unknown day, and a day split by another keeps a key of its own', () => {
  const shown = view(
    [childRow({ ended: T('2026-12-23T10:00:00Z') }), childRow({ ended: null }), childRow({ ended: T('2026-12-23T09:00:00Z') })],
    '2026-12-23T12:00:00Z',
    'UTC',
  );
  assert.deepEqual(shown.days.map((day) => [day.key, day.heading]), [
    ['2026-12-23', 'Today'],
    ['unknown', 'Unknown day'],
    ['2026-12-23#2', 'Today'],
  ]);
});

const rowsOf = (shown: ReturnType<typeof view>): any[] => shown.days.flatMap((day) => day.rows);

test('a row names when, who, what and how it ended', () => {
  const [row] = rowsOf(
    view(
      [
        childRow({
          issue: '12',
          kind: known('work'),
          pr: 9,
          started: T('2026-12-23T10:00:00Z'),
          ended: T('2026-12-23T10:10:00Z'),
          duration: 600,
        }),
      ],
      '2026-12-23T12:00:00Z',
      'UTC',
      { trackers: { alpha: { name: 'github', scope: 'owner/repo' } } },
    ),
  );
  assert.deepEqual(row, {
    type: 'child',
    id: '01945f2c-0000-7000-8000-0000000000c1',
    tone: 'success',
    project: { name: 'alpha', colour: paletteSlot('alpha') },
    time: { text: '10:10', moment: { text: '10:10', exact: '2026-12-23 10:10:00 UTC', iso: '2026-12-23T10:10:00Z' }, started: 'started 10:00' },
    work: { issue: { text: '#12', href: 'https://github.com/owner/repo/issues/12' }, kind: 'work', note: null, log: { text: 'Open Child log', href: '/?open=01945f2c-0000-7000-8000-0000000000c1', shown: false } },
    outcome: { text: 'complete', settle: null, title: null },
    run: { text: '10m', percent: 100 },
    pr: { text: 'PR', number: 9, href: 'https://github.com/owner/repo/pull/9' },
  });
});

const outcomeOf = (over: object, pr: number | null = null): any =>
  rowsOf(view([childRow({ pr, ...over })], '2026-12-23T12:00:00Z', 'UTC'))[0].outcome;
const completed = (over: object) => ({ result: { went: 'succeeded', verdict: null, outcome: known('complete'), reason: null }, ...over });

test('the outcome falls back to the reason, then to none recorded', () => {
  const result = (over: object) => ({ result: { went: 'failed', verdict: null, outcome: null, reason: null, ...over } });
  assert.equal(outcomeOf(result({ reason: known('box-absent') })).text, 'box-absent');
  assert.equal(outcomeOf(result({})).text, 'none recorded');
  assert.equal(outcomeOf(result({ outcome: { case: 'unknown', written: 'stalled-for-good' } })).text, 'stalled-for-good');
});

test('a verdict is the outcome word of a research Child, coloured, and outranks the settle label of a pull request', () => {
  const verdict = (word: string) => completed({ settleReason: 'verdict', result: { went: 'succeeded', verdict: word, outcome: known('complete'), reason: null } });
  assert.deepEqual(outcomeOf(verdict('recommend')), { text: 'recommend', settle: 'success', title: 'verdict' });
  assert.deepEqual(outcomeOf(verdict('unclear')), { text: 'unclear', settle: 'warning', title: 'verdict' });
  assert.deepEqual(outcomeOf(verdict('reject'), 9), { text: 'reject', settle: 'muted', title: 'verdict' });
  assert.deepEqual(outcomeOf(verdict('maybe')), { text: 'maybe', settle: 'neutral', title: 'verdict' });
});

test('a completed Child with a pull request says what became of it, with the settle reason as written in its title', () => {
  const settled = (settleReason: string | null, mergedLater = false) => outcomeOf(completed({ settleReason, mergedLater }), 9);
  assert.deepEqual(settled('merged'), { text: 'merged', settle: 'success', title: 'merged' });
  assert.deepEqual(settled('auto-merge-enqueued'), { text: 'auto-merge queued', settle: 'warning', title: 'auto-merge-enqueued' });
  for (const reason of ['manual', 'merge-guard-hit', 'merge-guard-check-error', 'tuning-provenance', 'merge-blocked']) {
    assert.deepEqual(settled(reason), { text: 'left open', settle: 'warning', title: reason });
    assert.deepEqual(settled(reason, true), { text: 'merged later', settle: 'success', title: reason });
  }
  // A merged one that also merged later is still just merged.
  assert.deepEqual(settled('merged', true), { text: 'merged', settle: 'success', title: 'merged' });
  // A reason this build has no label for leaves the outcome its own word, the reason still behind it.
  assert.deepEqual(settled('newer-reason'), { text: 'complete', settle: null, title: 'newer-reason' });
  assert.deepEqual(settled(null), { text: 'complete', settle: null, title: null });
});

test('a Child that did not complete, or has no pull request, keeps its own word', () => {
  assert.deepEqual(outcomeOf(completed({ settleReason: 'merged' })), { text: 'complete', settle: null, title: null });
  const failed = { result: { went: 'failed', verdict: null, outcome: known('failed'), reason: null }, settleReason: 'merged' };
  assert.deepEqual(outcomeOf(failed, 9), { text: 'failed', settle: null, title: null });
});

test('every tone reaches its row', () => {
  const result = (went: string, over: object) => childRow({ result: { went, verdict: null, outcome: null, reason: null, ...over } });
  const rows = rowsOf(
    view(
      [result('succeeded', { outcome: known('complete') }), result('found-nothing', { reason: known('nothing-to-do') }), result('failed', { outcome: known('failed') })],
      '2026-12-23T12:00:00Z',
      'UTC',
    ),
  );
  assert.deepEqual(rows.map((row) => row.tone), ['success', 'neutral', 'failure']);
});

const timeOf = (over: object, zone = 'UTC'): any => rowsOf(view([childRow(over)], '2026-12-23T12:00:00Z', zone))[0].time;

test('the start names its date only when it is on an earlier day than the end', () => {
  const started = (start: string, end: string) => timeOf({ started: T(start), ended: T(end) }).started;
  assert.equal(started('2026-12-21T23:50:00Z', '2026-12-22T00:10:00Z'), 'started 21 Dec 23:50');
  assert.equal(started('2026-12-22T00:05:00Z', '2026-12-22T00:10:00Z'), 'started 00:05');
  assert.equal(timeOf({ started: null, ended: T('2026-12-22T00:10:00Z') }).started, null);
});

test('the clock times and the same day test are in the zone', () => {
  const time = (zone: string) => timeOf({ started: T('2026-12-22T23:30:00Z'), ended: T('2026-12-23T00:10:00Z') }, zone);
  assert.deepEqual([time('UTC').text, time('UTC').started], ['00:10', 'started 22 Dec 23:30']);
  assert.deepEqual([time('Europe/Paris').text, time('Europe/Paris').started], ['01:10', 'started 00:30']);
  assert.deepEqual([time('America/St_Johns').text, time('America/St_Johns').started], ['20:40', 'started 20:00']);
});

test('a Child with no end reads unknown, its start still behind it', () => {
  assert.deepEqual(timeOf({ started: T('2026-12-23T10:00:00Z'), ended: null }), { text: 'unknown', moment: null, started: 'started 23 Dec 10:00' });
});

test('each bar is its share of the longest run shown', () => {
  const run = (duration: number | null) => childRow({ duration });
  const rows = rowsOf(view([run(600), run(300), run(0), run(null), run(3725)], '2026-12-23T12:00:00Z', 'UTC'));
  assert.deepEqual(rows.map((row) => row.run), [
    { text: '10m', percent: 16 },
    { text: '5m', percent: 8 },
    { text: '0s', percent: 0 },
    null,
    { text: '1h 02m', percent: 100 },
  ]);
  const shown = rowsOf(view([run(600), run(300), run(0), run(null)], '2026-12-23T12:00:00Z', 'UTC'));
  assert.deepEqual(shown.map((row) => row.run?.percent), [100, 50, 0, undefined]);
  assert.equal(rowsOf(view([run(0)], '2026-12-23T12:00:00Z', 'UTC'))[0].run.percent, 0);
});

const linked = (over: object, tracker: { name: string; scope: string } | undefined): any =>
  rowsOf(view([childRow({ kind: known('work'), ...over })], '2026-12-23T12:00:00Z', 'UTC', { trackers: tracker === undefined ? {} : { alpha: tracker } }))[0];

test('a GitHub issue and pull request are linked, and another Tracker has no page to link to', () => {
  const github = linked({ issue: '12', pr: 9 }, { name: 'github', scope: 'owner/repo' });
  assert.deepEqual(github.work.issue, { text: '#12', href: 'https://github.com/owner/repo/issues/12' });
  assert.deepEqual(github.pr, { text: 'PR', number: 9, href: 'https://github.com/owner/repo/pull/9' });
  for (const tracker of [{ name: 'gitlab', scope: 'owner/repo' }, undefined]) {
    const other = linked({ issue: '12', pr: 9 }, tracker);
    assert.deepEqual(other.work.issue, { text: '#12', href: null });
    assert.deepEqual(other.pr, { text: 'PR #9', number: 9, href: null });
  }
});

test('a link is built only from a plain owner/repo and an issue of digits', () => {
  for (const scope of ['owner', 'a/b/c', '../repo', 'owner/..', 'o w/repo', 'owner/re"po', '/repo']) {
    const row = linked({ issue: '12', pr: 9 }, { name: 'github', scope });
    assert.equal(row.work.issue.href, null, scope);
    assert.equal(row.pr.href, null, scope);
  }
  const issue = linked({ issue: '12x' }, { name: 'github', scope: 'owner/repo' });
  assert.deepEqual(issue.work.issue, { text: '#12x', href: null });
});

test('a Child with no issue reads no claim, and one with no kind has none to say', () => {
  assert.deepEqual(linked({ issue: null }, undefined).work, { issue: { text: 'no claim', href: null }, kind: 'work', note: null, log: { text: 'Open Child log', href: '/?open=01945f2c-0000-7000-8000-0000000000c1', shown: false } });
  assert.equal(linked({ kind: null }, undefined).work.kind, null);
  assert.equal(linked({ kind: { case: 'unknown', written: null } }, undefined).work.kind, 'unknown');
});

test('a Child with no identity, or one that cannot be linked, has no log to open', () => {
  assert.equal(linked({ id: null }, undefined).work.log, null);
  assert.equal(linked({ id: 'a/b' }, undefined).work.log, null);
  assert.equal(linked({ id: null }, undefined).id, null);
});

test("a Project's own event goes among its Children by when it happened, worded as the Events page words it", () => {
  const shown = view(fixture('history').rows, '2026-01-03T01:10:00Z', 'UTC');
  assert.deepEqual(rowsOf(shown).map((row) => row.type), ['child', 'event', 'child']);
  assert.deepEqual(rowsOf(shown)[1], {
    type: 'event',
    id: '01945f2c-0000-7000-8000-0000000000e0',
    time: { text: '01:09', exact: '2026-01-03 01:09:30 UTC', iso: '2026-01-03T01:09:30Z' },
    project: { name: 'demo', colour: paletteSlot('demo') },
    sentence: ['Project resumed before its pause ended'],
  });
});

test('a Request is under the Project it targets, and a line with no Project to be under has no row', () => {
  const at = T('2026-12-23T10:00:00Z');
  // A row's own time may not read although its event has one.
  const event = (entry: object, when: number | null = at) => ({ row: 'event', at: when, event: { id: 'e', at, ...entry } });
  // A line that is not a known event carries no time of its own.
  const line = (entry: object) => ({ row: 'event', at: null, event: { id: 'e', ...entry } });
  const request = event({ kind: 'request-accepted', request: 'r1', requestKind: 'check-now', target: 'alpha', origin: { via: 'dashboard' } });
  const lost = event({ kind: 'resumed', project: 'beta' }, null);
  const shown = rowsOf(
    view(
      [request, line({ kind: 'unreadable', event: 'resumed', line: null }), line({ kind: 'not-json', line: 'x' }), event({ kind: 'stopping' }), lost],
      '2026-12-23T12:00:00Z',
      'UTC',
    ),
  );
  assert.deepEqual(shown.map((row) => [row.type, row.project.name]), [['event', 'alpha'], ['event', 'beta']]);
  assert.deepEqual(shown[0].sentence, ['Request to check alpha now accepted, made on the Dashboard']);
  assert.equal(shown[1].time, null);
  assert.deepEqual(view([request, lost], '2026-12-23T12:00:00Z', 'UTC').days.map((day) => day.heading), ['Today', 'Unknown day']);
});

const NOW = '2026-12-23T12:00:00Z';

test('the filter row links to all events, All, each plain Project and failures only, each keeping the other parameters', () => {
  const shown = view([childRow()], NOW, 'UTC', { projects: ['alpha', 'a b', 'beta'], filter: { project: 'beta', failed: false } }, '?theme=dark&before=x&size=5');
  assert.deepEqual(shown.filters, {
    events: { text: 'All events', href: '/events' },
    projects: [
      { text: 'All', href: '/?theme=dark&size=5', current: false },
      { text: 'alpha', href: '/?theme=dark&size=5&project=alpha', current: false },
      { text: 'beta', href: '/?theme=dark&size=5&project=beta', current: true },
    ],
    failed: { text: 'failures only', href: '/?theme=dark&size=5&failed=1', current: false },
  });
  const failures = view([childRow()], NOW, 'UTC', { filter: { project: null, failed: true } }, '?failed=1&project=x');
  assert.deepEqual(failures.filters.failed, { text: 'failures only', href: '/?project=x', current: true });
  assert.equal(failures.filters.projects[0]?.current, true);
});

test('an empty History says so, with the filters kept', () => {
  assert.deepEqual(view([], NOW).empty, { text: 'No Child has finished yet.', link: null });
  assert.deepEqual(view([], NOW, 'UTC', { filter: { project: 'alpha', failed: false } }).empty, { text: 'No finished Child matches.', link: null });
  assert.deepEqual(view([], NOW, 'UTC', { filter: { project: null, failed: true } }).empty, { text: 'No finished Child matches.', link: null });
  assert.deepEqual(view([], NOW, 'UTC', { paged: true }, '?before=x&theme=dark').empty, {
    text: 'No older Child.',
    link: { text: 'Newest', href: '/?theme=dark' },
  });
  assert.equal(view([childRow()], NOW).empty, null);
  assert.deepEqual(view([], NOW).days, []);
});

test('the end of History says there is no older Child, whatever the address holds, and nothing is said while an older Child remains', () => {
  const older = '01945f2c-0000-7000-8000-000000000005';
  const through = '01945f2c-0000-7000-8000-000000000009';
  assert.equal(view([childRow()], NOW, 'UTC', { older, through }, `?through=${through}`).noOlder, null);
  assert.equal(view([childRow()], NOW, 'UTC', { older }).noOlder, null);
  assert.equal(view([childRow()], NOW, 'UTC', { through }, `?through=${through}`).noOlder, 'No older Child.');
  assert.equal(view([childRow()], NOW).noOlder, 'No older Child.');
  // Nothing says so for a page with no Child to be older than.
  assert.equal(view([], NOW).noOlder, null);
  assert.equal(view([], NOW, 'UTC', { through }).noOlder, null);
});

test('a capped History says how many Children it shows at most', () => {
  assert.equal(view([childRow()], NOW, 'UTC', { capped: true, cap: 1000 }).capped, 'History shows at most 1000 Children at once.');
  assert.equal(view([childRow()], NOW).capped, null);
});

const ID = '01945f2c-0000-7000-8000-0000000000c1';

test("a row's link opens its Child on the Ledger and keeps the page's query, and an open row's link closes it", () => {
  const shut = rowsOf(view([childRow()], NOW, 'UTC', {}, '?project=alpha&tab=stderr&before=x'))[0];
  assert.deepEqual(shut.work.log, { text: 'Open Child log', href: `/?project=alpha&before=x&open=${ID}`, shown: false });
  const open = rowsOf(view([childRow()], NOW, 'UTC', {}, `?project=alpha&open=${ID}&tab=stderr`))[0];
  assert.deepEqual(open.work.log, { text: 'Close Child log', href: '/?project=alpha', shown: true });
  assert.equal(rowsOf(view([childRow({ id: null })], NOW))[0].work.log, null);
});

test('only the first row for the open Child is open, and none is when a Running card has it open', () => {
  const rows = [childRow(), childRow({ id: '01945f2c-0000-7000-8000-0000000000c2' }), childRow()];
  const query = parseQuery(`?open=${ID}`);
  const links = (onCard?: boolean) =>
    rowsOf(historyView(decodeHistory(pageOf(rows)), query, T(NOW), 'UTC', onCard)).map((row) => [row.work.log.text, row.work.log.shown]);
  assert.deepEqual(links(), [['Close Child log', true], ['Open Child log', false], ['Open Child log', false]]);
  assert.deepEqual(links(true), [['Open Child log', false], ['Open Child log', false], ['Open Child log', false]]);
});

test('the open Child stays in the filter links', () => {
  const shown = view([childRow()], NOW, 'UTC', {}, `?open=${ID}&tab=stderr`);
  assert.equal(shown.filters.failed.href, `/?open=${ID}&tab=stderr&failed=1`);
});

test('the next `through` is the last Child an older page shows, past any events and Children with no identity or an id unsafe for an address', () => {
  const a = '01945f2c-0000-7000-8000-000000000005';
  const b = '01945f2c-0000-7000-8000-000000000004';
  const event = { row: 'event', at: T('2026-12-23T10:00:00Z'), event: { at: T('2026-12-23T10:00:00Z'), id: a, kind: 'resumed', project: 'demo' } };
  const older = (...rows: object[]) => decodeHistory(pageOf(rows, {}));
  assert.equal(nextThrough(older(childRow({ id: a }), childRow({ id: b }))), b);
  assert.equal(nextThrough(older(childRow({ id: a }), childRow({ id: b }), event)), b);
  assert.equal(nextThrough(older(childRow({ id: a }), childRow({ id: null }))), a);
  assert.equal(nextThrough(older(childRow({ id: a }), childRow({ id: 'a b' }))), a);
  assert.equal(nextThrough(older(childRow({ id: null }))), null);
  assert.equal(nextThrough(older()), null);
});

test('another older page may load only while something is older, below the cap, and a Child can be named', () => {
  const id = '01945f2c-0000-7000-8000-000000000005';
  const older = '01945f2c-0000-7000-8000-000000000003';
  const page = (over: object, rows: object[] = [childRow({ id })]) => decodeHistory(pageOf(rows, over));
  assert.equal(mayLoadOlder(page({ older })), true);
  // At the end of History.
  assert.equal(mayLoadOlder(page({ older: null })), false);
  // A `through` page still sets `older` at the cap, but nothing loads past it.
  assert.equal(mayLoadOlder(page({ older, capped: true, cap: 1000 })), false);
  assert.equal(mayLoadOlder(page({ older }, [])), false);
  assert.equal(mayLoadOlder(page({ older }, [childRow({ id: null })])), false);
});

test('a History view names the Child to load beneath only while an older page may be loaded', () => {
  const older = '01945f2c-0000-7000-8000-000000000005';
  assert.equal(view([childRow()], NOW, 'UTC', { older }).loadBelow, ID);
  assert.equal(view([childRow()], NOW).loadBelow, null);
  assert.equal(view([childRow()], NOW, 'UTC', { older, capped: true, cap: 1000 }).loadBelow, null);
  assert.equal(view([], NOW, 'UTC', { older }).loadBelow, null);
});

const shownPage = (over: object = {}) => decodeHistory(pageOf([childRow()], { older: '01945f2c-0000-7000-8000-000000000005', ...over }));

test('an older load says how many Children it added, and nothing when none and nothing more to say', () => {
  assert.equal(olderLoaded(1, shownPage()), 'Loaded 1 older Child.');
  assert.equal(olderLoaded(3, shownPage()), 'Loaded 3 older Children.');
  assert.equal(olderLoaded(0, shownPage()), '');
});

test('an older load adds why no more will load: the cap first, else the end, else nothing', () => {
  assert.equal(olderLoaded(2, shownPage({ capped: true, cap: 1000 })), 'Loaded 2 older Children. History shows at most 1000 Children at once.');
  assert.equal(olderLoaded(0, shownPage({ capped: true, cap: 1000 })), 'History shows at most 1000 Children at once.');
  assert.equal(olderLoaded(1, shownPage({ older: null })), 'Loaded 1 older Child. No older Child.');
  assert.equal(olderLoaded(0, shownPage({ older: null })), 'No older Child.');
  assert.equal(olderLoaded(0, shownPage(), true), 'No older Child.');
  assert.equal(olderLoaded(1, shownPage({ capped: true, cap: 5, older: null }), true), 'Loaded 1 older Child. History shows at most 5 Children at once.');
});

test('a settled security Child shows its source where the issue is, and its note; other rows keep no note', () => {
  const [security, work] = rowsOf(
    view([childRow({ kind: known('security'), source: 'dependabot', note: 'filed 3 findings' }), childRow({ issue: '12', note: 'kept to itself' })], '2026-12-23T12:00:00Z', 'UTC'),
  );
  assert.deepEqual([security.work.issue, security.work.note], [{ text: 'dependabot', href: null }, 'filed 3 findings']);
  assert.deepEqual([work.work.issue.text, work.work.note], ['#12', null]);
});
