import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { pageNow } from '../data/clock.ts';
import { childView, decodeChild, ledgerLogsView, LOG_UNREADABLE, type ChildView } from './child.ts';
import { DecodeError } from './decode.ts';
import { paletteSlot } from './events-page.ts';
import { parseQuery } from './query.ts';

// Just after the ended fixture's Child ended.
const NOW = 1767402600;

const fixture = (name: string): any =>
  JSON.parse(readFileSync(new URL(`../../../../../tests/fixtures/dashboard-api/${name}.json`, import.meta.url), 'utf8'));

test('the golden running, ended and failed Children decode', () => {
  const running = decodeChild(fixture('child.running'));
  assert.equal(running.number, 11);
  assert.equal(running.result, null);
  assert.deepEqual(running.ciWait, { pr: 41, run: 907 });
  const ended = decodeChild(fixture('child.ended'));
  assert.equal(ended.result?.went, 'succeeded');
  assert.equal(ended.imageBuilds.length, 2);
  assert.equal(ended.logs.passes.length, 3);
  const failed = decodeChild(fixture('child.failed'));
  assert.deepEqual(failed.result?.outcome, { case: 'unknown', written: 'stalled-for-good' });
});

test('a Child with a renamed field, in the Child or its result, is rejected by its path', () => {
  const renamed = fixture('child.ended');
  renamed.startedAt = renamed.started;
  delete renamed.started;
  assert.throws(() => decodeChild(renamed), (error) => error instanceof DecodeError && error.path === '$.started');
  const result = fixture('child.ended');
  result.result.how = result.result.went;
  delete result.result.went;
  assert.throws(() => decodeChild(result), (error) => error instanceof DecodeError && error.path === '$.result.went');
  const log = fixture('child.ended');
  log.logs.passes[0].exists = true;
  assert.throws(() => decodeChild(log), (error) => error instanceof DecodeError && error.path === '$.logs.passes[0].exists');
});

const known = (word: string) => ({ case: 'known', word });
const ended = (result: object): any => ({ ...fixture('child.ended'), result: { went: 'succeeded', verdict: null, outcome: null, reason: null, ...result } });

test('an ended Child words its outcome as the verdict, else the outcome, else the reason, else none recorded', () => {
  const cases: Array<[object, string, string]> = [
    [{ went: 'succeeded', verdict: 'recommend', outcome: known('complete') }, 'recommend', 'success'],
    [{ went: 'succeeded', outcome: known('complete'), reason: known('nothing-to-do') }, 'complete', 'success'],
    [{ went: 'found-nothing', reason: known('nothing-to-do') }, 'nothing-to-do', 'neutral'],
    [{ went: 'failed', outcome: { case: 'unknown', written: 'stalled-for-good' } }, 'stalled-for-good', 'failure'],
    [{ went: 'failed', reason: { case: 'unknown', written: 'out-of-fuel' } }, 'out-of-fuel', 'failure'],
    [{ went: 'failed' }, 'none recorded', 'failure'],
    // A word of a newer build that is not plain is never carried, so only that something was written can be said.
    [{ went: 'failed', outcome: { case: 'unknown', written: null } }, 'unknown', 'failure'],
  ];
  for (const [result, text, tone] of cases) {
    const outcome = childView(decodeChild(ended(result)), parseQuery(''), NOW).facts.find((fact) => fact.label === 'Outcome');
    assert.deepEqual(outcome, { label: 'Outcome', kind: 'outcome', text, tone }, JSON.stringify(result));
  }
});

const lines = (view: ChildView): Array<[string, string]> => view.facts.map((fact) => [fact.label, fact.text]);

test('a running Child says what it has, the time it has run, and what it waits on', () => {
  // 02:00 UTC, five minutes on.
  const view = childView(decodeChild(fixture('child.running')), parseQuery(''), 1767405900, 'UTC');
  assert.deepEqual(lines(view), [
    ['Project', 'demo'],
    ['Kind', 'work'],
    ['Issue', 'none'],
    ['Slot', '1'],
    ['Outcome', 'none yet: this Child is still running'],
    ['Note', 'none'],
    ['Why', 'none'],
    ['Started', '2026-01-03 02:00'],
    ['Ended', 'unknown'],
    ['Duration', 'still running, 5m'],
    ['CI', 'waiting on CI run 907'],
    ['Pull request', '#41'],
  ]);
  assert.equal(view.title, 'Child 11 of demo');
  assert.equal(view.heading, 'Child 11 of demo, started 2026-01-03T02:00:00Z');
  assert.equal(view.colour, paletteSlot('demo'));
});

test('a running Child never shows a fraction of a second in how long it has run', () => {
  const drawn = pageNow(() => (1767405600 + 7) * 1000 + 318);
  const view = childView(decodeChild(fixture('child.running')), parseQuery(''), drawn, 'UTC');
  assert.equal(view.facts.find((fact) => fact.label === 'Duration')?.text, 'still running, 7s');
});

test('an ended Child says how it went, and when, on the clock of the zone asked for', () => {
  const view = childView(decodeChild(fixture('child.ended')), parseQuery(''), 1767500000, 'Asia/Tokyo');
  assert.deepEqual(lines(view), [
    ['Project', 'demo'],
    ['Kind', 'work'],
    ['Issue', '212'],
    ['Slot', '1'],
    ['Outcome', 'complete'],
    ['Note', 'merged after a fix'],
    ['Why', 'verdict landed'],
    ['Started', '2026-01-03 10:00'],
    ['Ended', '2026-01-03 10:09'],
    ['Duration', '9m'],
    ['Pull request', '#41'],
  ]);
  const ended = view.facts.find((fact) => fact.label === 'Ended');
  assert.deepEqual(ended?.kind === 'time' && ended.moment, {
    text: '2026-01-03 10:09',
    exact: '2026-01-03 10:09:05 GMT+9',
    iso: '2026-01-03T01:09:05Z',
  });
  const failed = childView(decodeChild(fixture('child.failed')), parseQuery(''), 1767500000, 'UTC');
  assert.deepEqual(failed.facts.find((fact) => fact.label === 'Outcome'), { label: 'Outcome', kind: 'outcome', text: 'stalled-for-good', tone: 'failure' });
  assert.equal(failed.facts.find((fact) => fact.label === 'Duration')?.text, '30s');
});

test('a time it cannot place, a clock set back and a Child that ran backwards are worded, not drawn as numbers', () => {
  const backwards = { ...fixture('child.ended'), ended: 1767401000 };
  assert.equal(childView(decodeChild(backwards), parseQuery(''), NOW, 'UTC').facts.find((fact) => fact.label === 'Duration')?.text, 'unknown');
  const noEnd = { ...fixture('child.ended'), ended: null };
  const view = childView(decodeChild(noEnd), parseQuery(''), NOW, 'UTC');
  assert.deepEqual(['Ended', 'Duration'].map((label) => view.facts.find((fact) => fact.label === label)?.text), ['unknown', 'unknown']);
  // The clock was set back: now is before the start.
  const early = childView(decodeChild(fixture('child.running')), parseQuery(''), 1767400000, 'UTC');
  assert.equal(early.facts.find((fact) => fact.label === 'Duration')?.text, 'still running, 0s');
});

test('what a Child waits on is the run if it is known, else its pull request, else just CI', () => {
  const waiting = (ciWait: object): string | undefined =>
    childView(decodeChild({ ...fixture('child.running'), ciWait }), parseQuery(''), NOW, 'UTC').facts.find((fact) => fact.label === 'CI')?.text;
  assert.equal(waiting({ pr: 41, run: 907 }), 'waiting on CI run 907');
  assert.equal(waiting({ pr: null, run: 907 }), 'waiting on CI run 907');
  assert.equal(waiting({ pr: 41, run: null }), 'waiting on CI for its PR #41');
  assert.equal(waiting({ pr: null, run: null }), 'waiting on CI');
});

const factOf = (child: object, label: string): any =>
  childView(decodeChild(child), parseQuery(''), NOW, 'UTC').facts.find((fact) => fact.label === label);

test('with a GitHub Tracker, the Issue and the Pull request link to its pages', () => {
  const ended = fixture('child.ended');
  assert.deepEqual([factOf(ended, 'Issue').text, factOf(ended, 'Issue').href], ['212', 'https://github.com/owner/repo/issues/212']);
  assert.deepEqual([factOf(ended, 'Pull request').text, factOf(ended, 'Pull request').href], ['#41', 'https://github.com/owner/repo/pull/41']);
});

test('with a GitHub Tracker, the CI wait links the run if it is known, else its pull request, else is plain', () => {
  const github = { name: 'github', scope: 'owner/repo' };
  const href = (ciWait: object): string | null => factOf({ ...fixture('child.running'), tracker: github, ciWait }, 'CI').href;
  assert.equal(href({ pr: 41, run: 907 }), 'https://github.com/owner/repo/actions/runs/907');
  assert.equal(href({ pr: null, run: 907 }), 'https://github.com/owner/repo/actions/runs/907');
  assert.equal(href({ pr: 41, run: null }), 'https://github.com/owner/repo/pull/41');
  assert.equal(href({ pr: null, run: null }), null);
});

test('without a Tracker that has pages to link to, no fact links and the words are as ever', () => {
  const links = (child: object): unknown[] =>
    childView(decodeChild(child), parseQuery(''), NOW, 'UTC').facts.flatMap((fact) => (fact.kind === 'text' ? [[fact.label, fact.text, fact.href]] : []));
  const base = { ...fixture('child.ended'), ciWait: { pr: 41, run: 907 } };
  const linked = links(base);
  for (const tracker of [null, { name: 'gitlab', scope: 'owner/repo' }, { name: 'github', scope: 'owner/repo/extra' }, { name: 'github', scope: '../repo' }]) {
    const unlinked = links({ ...base, tracker });
    assert.deepEqual(unlinked, (linked as unknown[][]).map(([label, text]) => [label, text, null]));
  }
  assert.deepEqual(
    (linked as unknown[][]).filter(([, , href]) => href !== null).map(([label]) => label),
    ['Issue', 'CI', 'Pull request'],
  );
});

test('the Box image builds are lines of time and sentence, under their heading, without a link back to this Child', () => {
  const view = childView(decodeChild(fixture('child.ended')), parseQuery(''), NOW, 'UTC');
  assert.deepEqual(view.imageBuilds, {
    heading: 'Box image',
    rows: [
      { id: '01945f2c-0000-7000-8000-000000000002', time: { text: '2026-01-03 01:00', exact: '2026-01-03 01:00:01 UTC', iso: '2026-01-03T01:00:01Z' }, sentence: ['Child ', '1', ' began building its Box image'] },
      { id: '01945f2c-0000-7000-8000-000000000003', time: { text: '2026-01-03 01:00', exact: '2026-01-03 01:00:02 UTC', iso: '2026-01-03T01:00:02Z' }, sentence: ['Child ', '1', ' finished building its Box image'] },
    ],
  });
  // No heading over an empty list.
  assert.equal(childView(decodeChild(fixture('child.failed')), parseQuery(''), NOW, 'UTC').imageBuilds, null);
});

test('a line this build cannot read draws no row of the Box image, and one it only knows by name has no time', () => {
  const edited = fixture('child.ended');
  edited.imageBuilds = [
    { id: 'a', kind: 'not-json', line: '{"at":' },
    { id: 'b', kind: 'unknown', event: 'newer-thing', line: '{"event":"newer-thing"}' },
    edited.imageBuilds[0],
  ];
  const rows = childView(decodeChild(edited), parseQuery(''), NOW, 'UTC').imageBuilds?.rows;
  assert.deepEqual(rows?.map((row) => [row.id, row.time === null, row.sentence.join('')]), [
    ['b', true, 'newer-thing'],
    ['01945f2c-0000-7000-8000-000000000002', false, 'Child 1 began building its Box image'],
  ]);
});

const ID = '01945f2c-0000-7000-8000-000000000001';
const logsOf = (child: object, search = '') => childView(decodeChild(child), parseQuery(search), NOW, 'UTC').logs;

test('a Child has a tab for its Child log and one for each Pass log, the Child log selected unless the query names another', () => {
  const logs = logsOf(fixture('child.ended'));
  assert.equal(logs.label, 'Open Child');
  assert.equal(logs.tabsLabel, 'Logs');
  assert.deepEqual(logs.tabs, [
    { text: 'Child log', href: `/child/${ID}?tab=0`, current: true },
    { text: 'Pass log 1', href: `/child/${ID}?tab=1`, current: false },
    { text: 'Pass log 2', href: `/child/${ID}?tab=2`, current: false },
    { text: 'Pass log 3', href: `/child/${ID}?tab=3`, current: false },
  ]);
  // Not a tab of this Child, or not a number.
  for (const search of ['?tab=4', '?tab=x', '?tab=', '?tab=-1', '?tab=1.5']) {
    assert.equal(logsOf(fixture('child.ended'), search).tabs.findIndex((tab) => tab.current), 0, search);
  }
  assert.equal(logsOf(fixture('child.ended'), '?tab=2').tabs.findIndex((tab) => tab.current), 2);
});

test('the tabs keep the rest of the query, but not the time zone, which the browser has', () => {
  const logs = logsOf(fixture('child.ended'), '?look=dark&tz=%2B01:00&tab=2&log=raw');
  assert.equal(logs.tabs[1]?.href, `/child/${ID}?look=dark&log=raw&tab=1`);
});

const ledgerLogsOf = (child: object, search: string) => ledgerLogsView(decodeChild(child), parseQuery(search));

test('the logs view on the Ledger links its tabs and view switch to the Ledger with the open Child kept, and offers Close', () => {
  const logs = ledgerLogsOf(fixture('child.ended'), `?look=dark&open=${ID}&tab=1&tz=%2B01:00`);
  assert.equal(logs.tabs[2]?.href, `/?look=dark&open=${ID}&tab=2`);
  assert.equal(logs.tabs.findIndex((tab) => tab.current), 1);
  assert.deepEqual(logs.toggle, { text: 'as written', href: `/?look=dark&open=${ID}&tab=1&log=raw` });
  assert.deepEqual(logs.close, { text: 'Close', href: '/?look=dark' });
  assert.equal(ledgerLogsOf(fixture('child.ended'), `?open=${ID}`).close?.href, '/');
});

test('the logs view on the Child page offers no Close', () => {
  assert.equal(logsOf(fixture('child.ended')).close, null);
});

test('a Child with no Child log says so on its tab, and a log is none, pruned, missing, or shown as the Child log or a Pass log', () => {
  const none = { ...fixture('child.ended'), logs: { child: null, passes: [] } };
  assert.equal(logsOf(none).tabs[0]?.text, 'Child log (none)');
  assert.deepEqual(logsOf(none).body, { kind: 'none', text: 'none' });
  const pruned = fixture('child.ended');
  pruned.logs.child.state = 'pruned';
  assert.deepEqual(logsOf(pruned).body, { kind: 'pruned', text: 'pruned' });
  assert.deepEqual(logsOf(fixture('child.ended'), '?tab=3').body, { kind: 'missing', text: 'missing' });
  assert.deepEqual(logsOf(fixture('child.ended')).body, { kind: 'raw', label: 'Raw log', address: '/log/state/logs/child-1.log' });
});

test('a Pass log that reads as rows is shown so, with a toggle to it as written, and back', () => {
  const rows = logsOf(fixture('child.ended'), '?tab=1');
  assert.deepEqual(rows.body, { kind: 'readable', label: 'Readable log', address: '/log/state/logs/pass-1.log' });
  assert.deepEqual(rows.toggle, { text: 'as written', href: `/child/${ID}?tab=1&log=raw` });
  const raw = logsOf(fixture('child.ended'), '?tab=1&log=raw');
  assert.deepEqual(raw.body, { kind: 'raw', label: 'Raw log', address: '/log/state/logs/pass-1.log' });
  assert.deepEqual(raw.toggle, { text: 'readable', href: `/child/${ID}?tab=1` });
  // One that does not read as rows has nothing to toggle to, whatever the query asks.
  assert.equal(logsOf(fixture('child.ended'), '?tab=2').toggle, null);
  assert.equal(logsOf(fixture('child.ended'), '?tab=2&log=raw').body.kind, 'raw');
  assert.equal(logsOf(fixture('child.ended'), '?tab=3').toggle, null);
});

test('a log that is there but cannot be read says unreadable', () => {
  assert.equal(LOG_UNREADABLE, 'unreadable');
});

test('a Child whose start does not read says unknown of it, wherever it is worded', () => {
  for (const name of ['child.running', 'child.ended']) {
    const json = fixture(name);
    json.started = null;
    const view = childView(decodeChild(json), parseQuery(''), NOW);
    assert.equal(view.heading, `${view.title}, started unknown`);
    const lines = Object.fromEntries(view.facts.map((fact) => [fact.label, fact]));
    assert.equal(lines.Started?.text, 'unknown');
    assert.equal(lines.Started?.kind === 'time' && lines.Started.moment, null);
    assert.equal(lines.Duration?.text, name === 'child.running' ? 'still running' : 'unknown');
  }
});

test('a security Child has a Source fact after its Issue, and no other kind has one', () => {
  const labels = (child: object): string[] => childView(decodeChild(child), parseQuery(''), NOW, 'UTC').facts.map((fact) => fact.label);
  const security = { ...fixture('child.ended'), issue: null, source: 'dependabot' };
  assert.equal(factOf(security, 'Source').text, 'dependabot');
  assert.equal(labels(security)[labels(security).indexOf('Issue') + 1], 'Source');
  assert.equal(labels(fixture('child.ended')).includes('Source'), false);
});
