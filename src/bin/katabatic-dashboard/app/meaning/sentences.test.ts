import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { decodeEntry, decodeEventsPage, type Entry } from './events.ts';
import { sentence, type Phrase } from './sentences.ts';

const fixture = decodeEventsPage(
  JSON.parse(
    readFileSync(new URL('../../../../../tests/fixtures/dashboard-api/events.json', import.meta.url), 'utf8'),
  ),
);

/** A phrase as text, a link as `[text](href)`. */
const spoken = (phrase: Phrase): string =>
  phrase.map((word) => (typeof word === 'string' ? word : `[${word.text}](${word.href})`)).join('');

const said = (entry: Entry, zone = 'UTC'): string => spoken(sentence(entry, { zone }).words);

// What the server's old Events page said of the fixture's entries, by event id (its last two digits are
// distinct), taken from the page the server drew for the same State root.
const id = (tail: string): string => `01945f2c-0000-7000-8000-0000000000${tail}`;
const ofFixture = (tail: string): Entry => {
  const entry = fixture.events.find((entry) => entry.id === id(tail));
  assert.ok(entry, `no entry ${tail}`);
  return entry;
};

const table: Record<string, string> = {
  '01': 'Child [7](/child/01945f2c-0000-7000-8000-000000000007) started as a work Child',
  '07': 'Child [9](/child/01945f2c-0000-7000-8000-000000000009) started as a research Child',
  '3b': 'Child [11](/child/01945f2c-0000-7000-8000-00000000000b) started as a work Child',
  '08': 'Child [9](/child/01945f2c-0000-7000-8000-000000000009) (#212) was taken up across the upgrade and given an identity',
  '09': 'Child [9](/child/c-9) (#212) from an earlier Katabatic had already gone',
  '0a': 'Child [9](/child/c-9) (#212) from an earlier Katabatic was asked to stop',
  '0b': 'Child [9](/child/c-9) (#212) from an earlier Katabatic ended',
  '0d': 'Child [9](/child/c-9) claimed #212',
  '0e': 'Child [9](/child/c-9) began building its Box image',
  '0f': 'Child [9](/child/c-9) finished building its Box image',
  '10': 'Child [9](/child/c-9) (#212) started a build Box',
  '3c': 'Child [11](/child/01945f2c-0000-7000-8000-00000000000b) (#212) started a fix-pass-1 Box',
  '11': 'Child [9](/child/c-9) (#212) is waiting out a limit, reset 2026-01-03 05:00',
  '12': 'Child [9](/child/c-9) (#212) stopped waiting out a limit',
  '14': 'A recover Child settled #212: landed',
  '02': 'Child [7](/child/01945f2c-0000-7000-8000-000000000007) ended: complete',
  '16': 'Child [9](/child/c-9) wrote a report line that could not be decoded',
  '17': "Child [9](/child/c-9)'s turn expired",
  '18': 'Project Held: credentials: needs TOKEN + USER or KEY',
  '19': 'Project Held: foreign-claim: #213 (work)',
  '1a': 'Project hold ended: foreign-claim: #213',
  '1b': 'Project Held: mood',
  '1c': 'Project hold ended: mood',
  '1d': 'Box build passed',
  '1e': 'Foreign claims changed: #214',
  '1f': 'External blockers changed: #215 waits on other/repo#5',
  '20': 'Pool resized from 2 to 4',
  '21': 'Model account (host) limited',
  '22': 'Model account (host) released',
  '23': 'Project outside its Awake window, so it starts nothing',
  '24': 'Project inside its Awake window again',
  '25': 'Project started Backing off',
  '26': 'Project stopped Backing off',
  '27': 'Demand changed: work 2, research 1, recover 3',
  '29': 'Asking for Demand was rate limited, reset 2026-01-03 06:00',
  '2a': 'Asking for Demand worked again',
  '2b': 'Late-merge sweep failed',
  '2c': 'Late-merge sweep recovered',
  '2d': 'Late merge recorded for #212',
  '2f': 'Request to check demo now accepted, made by sam at the command line',
  '30': 'Request to abort Child c-9 refused, made on the Dashboard: no running Child',
  '31': 'Backing-off wait ended early at a Request, so the Trial Child may start now',
  '32': 'Project paused until 2026-01-03 09:00, made by sam at the command line',
  '33': 'Project resumed before its pause ended',
  '34': "Project's pause ended at 2026-01-03 09:00",
  '35': 'Katabatic is stopping',
  '36': 'Katabatic began waiting to be replaced by build build-b',
  '37': 'Replacement by build build-b cancelled',
  '39': 'Replaced build build-a with build-b; 2 Children handed over',
  '3a': '3 events were lost from history between 2026-01-03 00:10 and 2026-01-03 00:20',
};

test('each fixture entry reads as the sentence today\'s page gives it', () => {
  for (const [tail, expected] of Object.entries(table)) assert.equal(said(ofFixture(tail)), expected, tail);
});

const pr = 'https://forge.test/o/r/pull/41';
const run = 'https://forge.test/o/r/actions/runs/907';
const link = (href: string, text = href): string => `[${text}](${href})`;

// The API carries no tool's own text and no URLs ("No field carries wording, markup or a URL",
// #615), so the app says the rest of today's sentence and gives a PR or run as its number. Each
// `swaps` pair is a stretch of `today` the app words differently or leaves out.
const leftOut: Record<string, { today: string; app: string; swaps: [string, string][] }> = {
  '0c': {
    today: 'Child 10 not started: launch-failed · no such image',
    app: 'Child 10 not started: launch-failed',
    swaps: [[' · no such image', '']],
  },
  '13': {
    today: `Child [9](/child/c-9) (#212) is waiting on CI run ${link(run)} for ${link(pr, 'its PR')}`,
    app: 'Child [9](/child/c-9) (#212) is waiting on CI run 907 for its PR #41',
    swaps: [[link(run), '907'], [link(pr, 'its PR'), 'its PR #41']],
  },
  '3d': {
    today: `Child [11](/child/01945f2c-0000-7000-8000-00000000000b) (#212) is waiting on CI run ${link(run)} for ${link(pr, 'its PR')}`,
    app: 'Child [11](/child/01945f2c-0000-7000-8000-00000000000b) (#212) is waiting on CI run 907 for its PR #41',
    swaps: [[link(run), '907'], [link(pr, 'its PR'), 'its PR #41']],
  },
  '15': {
    today: `Child [9](/child/c-9) (#212) ended: failed (exit 1) · landed · stuck · ci-red · pull request ${link(pr)}`,
    app: 'Child [9](/child/c-9) (#212) ended: failed (exit 1) · landed · stuck · pull request #41',
    swaps: [[' · ci-red', ''], [link(pr), '#41']],
  },
  '2e': {
    today: `Child [9](/child/c-9)'s pull request for #212 merged · ${link(pr)}`,
    app: "Child [9](/child/c-9)'s pull request for #212 merged · PR #41",
    swaps: [[link(pr), 'PR #41']],
  },
  '28': {
    today: 'Asking for Demand failed: exit · probe died',
    app: 'Asking for Demand failed: exit',
    swaps: [[' · probe died', '']],
  },
  '38': {
    today: 'Replacement by build build-b failed: exec failed',
    app: 'Replacement by build build-b failed',
    swaps: [[': exec failed', '']],
  },
};

test('the entries the API carries less of say what it carries, and differ from today only as listed', () => {
  for (const [tail, { today, app, swaps }] of Object.entries(leftOut)) {
    assert.equal(said(ofFixture(tail)), app, tail);
    const swapped = swaps.reduce((words, [from, to]) => words.split(from).join(to), today);
    assert.equal(swapped, app, `${tail}: today's words, less its swaps`);
  }
});

const shown = (entry: Entry) => {
  const { words, line } = sentence(entry, { zone: 'UTC' });
  return { words: spoken(words), line };
};

test('an unknown kind shows its name, and its line as written', () => {
  const line = '{"schema":1,"at":"2026-01-03T01:00:02Z","event":"sleeping-on-it","project":"demo","depth":{"layers":3}}';
  assert.deepEqual(shown(ofFixture('03')), { words: 'sleeping-on-it', line });
  assert.deepEqual(shown({ kind: 'unknown', id: 'x', event: null, line: '{"at":1}' }), {
    words: '(no kind)',
    line: '{"at":1}',
  });
  // Markup in a line is only text: nothing here turns it into a link.
  assert.deepEqual(shown({ kind: 'unknown', id: 'x', event: '<b>', line: '<i>' }), { words: '<b>', line: '<i>' });
});

test('a known kind whose fields do not read shows its name and, when it has one, its line', () => {
  assert.deepEqual(shown(ofFixture('04')), {
    words: 'child-ended: its fields could not be read',
    line: '{"schema":1,"at":"2026-01-03T01:00:03Z","event":"child-ended","project":"demo"}',
  });
  assert.deepEqual(shown(ofFixture('05')), {
    words: 'child-started: its fields could not be read',
    line: null,
  });
});

test('a line this Dashboard is not built for, or that is not JSON, is shown raw with why', () => {
  assert.deepEqual(shown(ofFixture('06')), {
    words: 'Shown raw, not interpreted: it carries a marker this Dashboard was not built for.',
    line: '{"schema":2,"at":"2026-01-03T01:00:05Z","event":"child-started"}',
  });
  assert.deepEqual(shown(ofFixture('ff')), {
    words: 'Shown raw, not interpreted: it is not valid JSON (a write may have been cut short).',
    line: '{"schema":1,"at":',
  });
});

const others = ['03', '04', '05', '06', 'ff'];

test('the tables and the entries shown raw cover every entry of the fixture', () => {
  const covered = new Set([...Object.keys(table), ...Object.keys(leftOut), ...others].map(id));
  assert.deepEqual(
    fixture.events.map((entry) => entry.id).filter((entryId) => !covered.has(entryId)),
    [],
  );
  assert.equal(covered.size, fixture.events.length);
});

// An entry of the fixture with other facts, for what the fixture has no entry of.
const like = (tail: string, change: Record<string, unknown>, drop: string[] = []): Entry => {
  const entry: Record<string, unknown> = { ...ofFixture(tail) };
  for (const name of drop) delete entry[name];
  return { ...entry, ...change } as Entry;
};

test('a time is worded in the zone it is given', () => {
  const reset = ofFixture('11');
  assert.equal(said(reset, 'UTC'), 'Child [9](/child/c-9) (#212) is waiting out a limit, reset 2026-01-03 05:00');
  assert.equal(said(reset, 'Asia/Kolkata'), 'Child [9](/child/c-9) (#212) is waiting out a limit, reset 2026-01-03 10:30');
  assert.equal(said(reset, 'America/New_York'), 'Child [9](/child/c-9) (#212) is waiting out a limit, reset 2026-01-03 00:00');
  // The date moves with the zone, and midnight reads as 00, not 24.
  assert.equal(said(ofFixture('34'), 'Pacific/Honolulu'), "Project's pause ended at 2026-01-02 23:00");
  // With no zone it is the browser's, which a test cannot pin.
  assert.match(spoken(sentence(reset).words), /, reset \d{4}-\d\d-\d\d \d\d:\d\d$/);
});

test('a limit that reported no reset says only that the Child is waiting', () => {
  assert.equal(said(like('11', {}, ['reset'])), 'Child [9](/child/c-9) (#212) is waiting out a limit');
  assert.equal(said(like('29', {}, ['reset'])), 'Asking for Demand was rate limited');
});

test('a Child links to its own page only when asked, and only by an id that is plain', () => {
  const started = ofFixture('01');
  assert.equal(spoken(sentence(started, { linkChild: false }).words), 'Child 7 started as a work Child');
  for (const childId of ['a b', '', 'c/1', 'c?x']) {
    assert.equal(said(like('01', { childId })), 'Child 7 started as a work Child', childId);
  }
  assert.equal(said(like('01', {}, ['childId'])), 'Child 7 started as a work Child');
  assert.equal(said(like('01', { childId: 'a.b_c~d:e-1' })), 'Child [7](/child/a.b_c~d:e-1) started as a work Child');
  // A Child that was not started has no page, whatever its id.
  assert.equal(said(like('0c', { childId: 'c-10' })), 'Child 10 not started: launch-failed');
});

test('a sentence names the issue only where the event has one', () => {
  assert.equal(said(like('08', {}, ['issue'])), 'Child [9](/child/01945f2c-0000-7000-8000-000000000009) was taken up across the upgrade and given an identity');
  assert.equal(said(like('09', {}, ['issue'])), 'Child [9](/child/c-9) from an earlier Katabatic had already gone');
  assert.equal(said(like('15', {}, ['issue'])), 'Child [9](/child/c-9) ended: failed (exit 1) · landed · stuck · pull request #41');
});

test('a Box with no phase is a Box, and a CI wait with no run began', () => {
  assert.equal(said(like('10', {}, ['phase'])), 'Child [9](/child/c-9) (#212) started a Box');
  assert.equal(said(like('13', {}, ['run'])), 'Child [9](/child/c-9) (#212) began waiting on CI for its PR #41');
});

test('an ended Child reads its outcome, else its reason, else how it exited, then what went wrong', () => {
  const ended = (change: Record<string, unknown>, drop: string[] = []) =>
    said(like('15', change, ['issue', 'pr', 'note', 'recover', 'outcome', 'reason', 'signal', ...drop]));
  assert.equal(
    ended({ outcome: 'failed', code: 2, recover: 'released', note: 'budget' }),
    'Child [9](/child/c-9) ended: failed (exit 2) · released · budget',
  );
  assert.equal(ended({ reason: 'nothing-to-do' }, ['code']), 'Child [9](/child/c-9) ended: nothing-to-do');
  assert.equal(ended({ reason: 'nothing-to-do', code: 0 }), 'Child [9](/child/c-9) ended: nothing-to-do');
  assert.equal(ended({}, ['code']), 'Child [9](/child/c-9) ended: exited');
  assert.equal(ended({ code: 0 }), 'Child [9](/child/c-9) ended: exited');
  assert.equal(ended({ outcome: 'complete', reason: 'x', code: 0 }), 'Child [9](/child/c-9) ended: complete');
});

test('a pull request merged with no Child is a late merge', () => {
  assert.equal(
    said(like('2e', {}, ['child', 'childId', 'slot', 'pr'])),
    'Pull request for #212 merged late',
  );
  assert.equal(said(like('2e', { late: true }, ['child', 'childId', 'slot'])), 'Pull request for #212 merged late · PR #41');
  assert.equal(said(like('2e', {}, ['pr'])), "Child [9](/child/c-9)'s pull request for #212 merged");
});

test('a Request reads as who asked, what for and why it was refused', () => {
  const asked = (kind: string, target: string) =>
    like('2f', { requestKind: kind, target, origin: { via: 'cli', user: 'alice' } });
  assert.equal(said(asked('check-now', 'demo')), 'Request to check demo now accepted, made by alice at the command line');
  assert.equal(said(asked('try-again', 'demo')), 'Request to try demo again accepted, made by alice at the command line');
  assert.equal(said(asked('abort', 'c-1')), 'Request to abort Child c-1 accepted, made by alice at the command line');
  assert.equal(
    said(like('2f', { origin: { via: 'cli', user: '' } })),
    'Request to check demo now accepted, made by the command line',
  );
  assert.equal(said(like('2f', { origin: { via: 'dashboard' } })), 'Request to check demo now accepted, made on the Dashboard');

  const words: [string, string][] = [
    ['no-such-project', 'no such Project'],
    ['disabled', 'Project is disabled'],
    ['asleep', 'Project is outside its Awake window'],
    ['paused', 'Project is Paused'],
    ['rate-limited', 'Project is rate limited'],
    ['stale', 'Request is too old'],
    ['unreadable', 'Request file could not be read'],
    ['not-backing-off', 'Project is not Backing off'],
    ['no-such-child', 'no running Child'],
  ];
  for (const [reason, why] of words) {
    const refused = like('30', {
      reason,
      requestKind: 'check-now',
      target: 'demo',
      origin: { via: 'cli', user: 'alice' },
    });
    assert.equal(said(refused), `Request to check demo now refused, made by alice at the command line: ${why}`, reason);
  }
});

test('an unreadable Request, with no kind, target or origin, is named by its id', () => {
  const bare = (change: Record<string, unknown> = {}) =>
    like('30', { request: 'r1', reason: 'unreadable', ...change }, ['requestKind', 'target', 'origin']);
  assert.equal(said(bare()), 'Request r1 refused: Request file could not be read');
  assert.equal(said(bare({ target: 'demo' })), 'Request for demo refused: Request file could not be read');
  assert.equal(
    said(bare({ requestKind: 'try-again' })),
    'Request to try unknown again refused: Request file could not be read',
  );
});

test('a pause says who made it, when it says', () => {
  const paused = (origin?: unknown) => like('32', origin === undefined ? {} : { origin }, origin === undefined ? ['origin'] : []);
  assert.equal(said(paused()), 'Project paused until 2026-01-03 09:00');
  assert.equal(said(paused({ via: 'dashboard' })), 'Project paused until 2026-01-03 09:00, made on the Dashboard');
  assert.equal(said(paused({ via: 'cli', user: '' })), 'Project paused until 2026-01-03 09:00, made by the command line');
});

test('a Hold reads as its cause and what it needs, and its end as its cause', () => {
  const held = (cause: string, change: Record<string, unknown> = {}) => like('1b', { cause, ...change }, ['name']);
  assert.equal(said(held('box')), 'Project Held: box');
  assert.equal(said(held('runtime')), 'Project Held: runtime');
  assert.equal(said(held('model-account')), 'Project Held: model-account');
  assert.equal(said(held('credentials', { need: [], files: [] })), 'Project Held: credentials: needs none');
  assert.equal(said(held('credentials', { need: [['A']], files: [] })), 'Project Held: credentials: needs A');
  assert.equal(said(held('foreign-claim', { issues: [] })), 'Project Held: foreign-claim: none');
  assert.equal(said(held('foreign-claim', { issues: [{ issue: 1, kind: 'work' }, { issue: 2, kind: 'research' }] })), 'Project Held: foreign-claim: #1 (work), #2 (research)');
  assert.equal(said(like('1b', { name: null })), 'Project Held: unknown cause');
  assert.equal(said(like('1b', { name: '<i>' })), 'Project Held: <i>');

  const ended = (cause: string, change: Record<string, unknown> = {}) => like('1c', { cause, ...change }, ['name']);
  for (const cause of ['credentials', 'runtime']) assert.equal(said(ended(cause)), `Project hold ended: ${cause}`);
  assert.equal(said(ended('box', { output: '/l/box.log' })), 'Project hold ended: box');
  assert.equal(said(ended('foreign-claim', { issues: [{ issue: 1, kind: 'work' }, { issue: 2, kind: 'work' }] })), 'Project hold ended: foreign-claim: #1, #2');
  assert.equal(said(ended('foreign-claim', { issues: [] })), 'Project hold ended: foreign-claim: none');
  assert.equal(said(like('1c', { name: null })), 'Project hold ended: unknown cause');
});

test('a list of claims or blockers that is empty reads as none, and a model account is named', () => {
  assert.equal(said(like('1e', { issues: [] })), 'Foreign claims changed: none');
  assert.equal(said(like('1f', { issues: [] })), 'External blockers changed: none');
  assert.equal(
    said(like('1f', { issues: [{ issue: 1, blocker: 'a#1', state: 'open' }, { issue: 2, blocker: 'b#2', state: 'open' }] })),
    'External blockers changed: #1 waits on a#1, #2 waits on b#2',
  );
  assert.equal(said(like('21', { account: 'acct-a' })), 'Model account acct-a limited');
  assert.equal(said(like('22', { account: 'acct-a' })), 'Model account acct-a released');
});

test('a failed probe says its cause', () => {
  assert.equal(said(like('28', { cause: 'timed-out' })), 'Asking for Demand failed: timed-out');
});

// A security Child's events name its source where another's name an issue.
const ofSource = (tail: string, source: string): Entry => {
  const raw: Record<string, unknown> = { ...ofFixture(tail), source };
  delete raw.issue;
  return decodeEntry(raw, '');
};

test("a security Child's claim reads as its source", () => {
  assert.equal(said(ofSource('0d', 'dependabot')), 'Child [9](/child/c-9) claimed dependabot');
});

test('a claim naming neither issue nor source reads as work', () => {
  const raw: Record<string, unknown> = { ...ofFixture('0d') };
  delete raw.issue;
  assert.equal(said(decodeEntry(raw, '')), 'Child [9](/child/c-9) claimed work');
});

test("a security Child's other events name its source where an issue would go", () => {
  assert.equal(said(ofSource('10', 'dependabot')), 'Child [9](/child/c-9) (dependabot) started a build Box');
  assert.equal(said(ofSource('12', 'dependabot')), 'Child [9](/child/c-9) (dependabot) stopped waiting out a limit');
  assert.equal(said(ofSource('0b', 'dependabot')), 'Child [9](/child/c-9) (dependabot) from an earlier Katabatic ended');
  assert.equal(said(ofSource('15', 'dependabot')), 'Child [9](/child/c-9) (dependabot) ended: failed (exit 1) · landed · stuck · pull request #41');
  // With neither an issue nor a source, the Child has nothing to name.
  assert.equal(said(like('10', {}, ['issue'])), 'Child [9](/child/c-9) started a build Box');
});
