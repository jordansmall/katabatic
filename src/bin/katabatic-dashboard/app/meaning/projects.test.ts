import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { DecodeError } from './decode.ts';
import { paletteSlot } from './events-page.ts';
import { parseQuery } from './query.ts';
import { decodeLive, type LiveProject } from './live.ts';
import { attrPath, cardFacts, COPY, decodeProjects, poolSettings, projectSettings, projectsView, spanPhrase, stateWord, type Fact, type HoldMore, type ProjectCard, type ProjectMore } from './projects.ts';

const fixture = (name: string): unknown =>
  JSON.parse(readFileSync(new URL(`../../../../../tests/fixtures/dashboard-api/${name}.json`, import.meta.url), 'utf8'));

test('the golden projects.json decodes, and joins the golden live.json by Project', () => {
  const projects = decodeProjects(fixture('projects'));
  const live = decodeLive(fixture('live'));
  assert.deepEqual(
    projects.projects.map((project) => project.name),
    live.projects.map((project) => project.name),
  );
  for (const [at, project] of projects.projects.entries()) {
    assert.equal(project.held.length, live.projects[at]?.held.length, project.name);
    assert.equal(project.blockerErrors.length, live.projects[at]?.externalBlockers.length, project.name);
  }
});

test('a Projects answer with a renamed or extra field is rejected, named by its path', () => {
  const edited = fixture('projects') as any;
  edited.projects[1].held[0].because = 'x';
  assert.throws(
    () => decodeProjects(edited),
    (error) => error instanceof DecodeError && error.path === '$.projects[1].held[0].because',
  );
});

test('a Projects answer carries why the status file was not read, or null', () => {
  assert.equal(decodeProjects(fixture('projects')).unread, null);
  const edited = fixture('projects') as any;
  edited.unread = { why: 'It is not valid JSON (EOF).', text: '{"at":' };
  assert.deepEqual(decodeProjects(edited).unread, { why: 'It is not valid JSON (EOF).', text: '{"at":' });
  edited.unread = { why: 'x' };
  assert.throws(() => decodeProjects(edited), (error) => error instanceof DecodeError && error.path === '$.unread.text');
  delete edited.unread;
  assert.throws(() => decodeProjects(edited), (error) => error instanceof DecodeError && error.path === '$.unread');
});

const quiet = (): LiveProject => decodeLive(fixture('live')).projects[0] as LiveProject;
const made = (changes: Partial<LiveProject>): LiveProject => ({ ...quiet(), ...changes });
const pause = { made: null, origin: null, ends: 1767323045 };
const held = { cause: 'box' } as const;
const demandOf = (count: number | null) => ({ work: { count, asked: 1767322860, failed: false } });

test('a Project is named by the first condition that holds of it, with its tone', () => {
  const cases: [string, Partial<LiveProject>, string, string][] = [
    ['disabled outranks all', { enabled: false, asleep: true, pause, held: [held] }, 'disabled', 'muted'],
    ['asleep outranks Paused', { asleep: true, pause, held: [held] }, 'asleep', 'muted'],
    ['Paused outranks Held', { pause, held: [held], running: 2 }, 'Paused', 'warning'],
    ['Held outranks Backing off', { held: [held], backingOff: { failures: 1, nextTrial: null } }, 'Held', 'warning'],
    ['Backing off outranks a failing probe', { backingOff: { failures: 1, nextTrial: null }, probeFailed: true }, 'Backing off', 'failure'],
    ['a failing probe outranks running', { probeFailed: true, running: 3 }, 'probe failing', 'failure'],
    ['running outranks Demand', { running: 3, demand: demandOf(2) }, 'running 3', 'muted'],
    ['Demand of some', { demand: demandOf(2) }, 'has Demand', 'muted'],
    ['Demand of none', { demand: demandOf(0) }, 'idle', 'muted'],
    ['Demand of an unknown count', { demand: demandOf(null) }, 'idle', 'muted'],
    ['nothing at all', { running: null }, 'idle', 'muted'],
    ['an enabled unknown is not disabled', { enabled: null }, 'idle', 'muted'],
  ];
  for (const [name, changes, word, tone] of cases) assert.deepEqual(stateWord(made(changes)), { word, tone }, name);
});

const NOW = Date.parse('2026-01-02T12:00:00Z') / 1000;
const at = (iso: string): number => Date.parse(iso) / 1000;

const said = (fact: Fact): string =>
  fact.map((part) => (typeof part === 'string' ? part : 'moment' in part ? part.moment.text : part.code)).join('');
const factsOf = (project: LiveProject, more?: Partial<ProjectMore>): string[] =>
  cardFacts(project, { ...noMore(project.name), ...more }, NOW, 'UTC').map(said);
const nothingMore: HoldMore = { reason: null, written: null, stampedAt: null };
const noMore = (name: string): ProjectMore => ({ name, held: [], blockerErrors: [], pauseEnds: null, nextTrial: null, lastSweepEnded: null, demandAsked: {} });

test('each Held cause reads as a sentence, and an unknown one shows by the cause as written', () => {
  const cases: [string, LiveProject['held'][number], HoldMore, string][] = [
    [
      'credentials, one file with a line',
      { cause: 'credentials', need: [['A', 'B'], ['C']], files: [{ path: '/etc/keys', problem: 'malformed', line: 3 }] },
      nothingMore,
      'Held for credentials: needs A + B or C; /etc/keys malformed at line 3.',
    ],
    [
      'credentials, a file without a line',
      { cause: 'credentials', need: [['A']], files: [{ path: '/k', problem: 'missing', line: null }] },
      nothingMore,
      'Held for credentials: needs A; /k missing.',
    ],
    [
      'a foreign claim with its history and stamp',
      { cause: 'foreign-claim', issues: [{ kind: 'github', issue: 42 }, { kind: 'jira', issue: 7 }], history: 'not-katabatic', stampedAt: at('2026-01-02T03:04:05Z') },
      nothingMore,
      'Held for a Foreign claim on github 42, jira 7 (not-katabatic), stamped 03:04.',
    ],
    [
      'a foreign claim with neither',
      { cause: 'foreign-claim', issues: [{ kind: 'github', issue: 42 }], history: null, stampedAt: null },
      nothingMore,
      'Held for a Foreign claim on github 42.',
    ],
    ['a Box', { cause: 'box' }, nothingMore, 'Held until its Box is built.'],
    ['a Runtime with no reason', { cause: 'runtime' }, nothingMore, 'Held for its Runtime.'],
    ['a Runtime with a reason', { cause: 'runtime' }, { reason: 'docker is down', written: null, stampedAt: null }, 'Held for its Runtime: docker is down.'],
    ['a Runtime reason loses one trailing full stop', { cause: 'runtime' }, { reason: 'docker is down..', written: null, stampedAt: null }, 'Held for its Runtime: docker is down..'],
    ['a Model account', { cause: 'model-account' }, nothingMore, 'Held while its Model account waits out a limit.'],
    ['an unknown cause written with no name', { cause: 'unknown', name: null }, nothingMore, 'unknown cause'],
    ['an unknown cause by its name', { cause: 'unknown', name: 'from-the-future' }, { reason: null, written: 'from-the-future', stampedAt: null }, 'from-the-future'],
    ['an unknown cause written with spaces shows as written', { cause: 'unknown', name: null }, { reason: null, written: 'a new cause', stampedAt: null }, 'a new cause'],
  ];
  for (const [name, cause, more, sentence] of cases) {
    assert.deepEqual(factsOf(made({ held: [cause] }), { held: [more] }), [sentence], name);
  }
  assert.deepEqual(factsOf(made({ held: [{ cause: 'runtime' }] }), { held: [{ reason: 'down.', written: null, stampedAt: null }] }), ['Held for its Runtime: down.']);
});

test('a pause, Backing off, the probe and the sweep are each a fact, a time within a day as the clock', () => {
  const cases: [string, Partial<LiveProject>, string[]][] = [
    ['paused, even for a pause not fully read', { pause: { made: null, origin: null, ends: at('2026-01-02T13:30:00Z') } }, ['Paused until 13:30']],
    ['paused to a day away', { pause: { made: null, origin: null, ends: at('2026-01-05T13:30:00Z') } }, ['Paused until Mon 5 Jan 13:30']],
    ['paused with no end that can be read', { pause: { made: null, origin: null, ends: null } }, ['Paused until an unknown time']],
    ['one failure, a trial to come', { backingOff: { failures: 1, nextTrial: at('2026-01-02T12:30:00Z') } }, ['Backing off after 1 failure; next Trial Child 12:30']],
    ['several failures, a trial running', { backingOff: { failures: 3, nextTrial: null } }, ['Backing off after 3 failures; a Trial Child is running']],
    ['a probe that fails, with its interval', { probeFailed: true, probeIntervalSeconds: 60 }, ['probe failing, every 60s']],
    ['a probe that works', { probeIntervalSeconds: 30 }, ['probe ok, every 30s']],
    ['a failing probe with no interval', { probeFailed: true }, ['probe failing']],
    ['a sweep that failed before any ended', { sweepFailing: true }, ['sweep failing; none ended yet']],
    ['a sweep that last succeeded', { lastSweep: { ended: at('2026-01-02T11:00:00Z'), succeeded: true } }, ['sweep ok; last ended 11:00, succeeded']],
    ['a sweep failing after one ended and failed', { sweepFailing: true, lastSweep: { ended: at('2026-01-02T11:00:00Z'), succeeded: false } }, ['sweep failing; last ended 11:00, failed']],
    ['a sweep never run and not failing', {}, []],
  ];
  for (const [name, changes, facts] of cases) assert.deepEqual(factsOf(made(changes)), facts, name);
});

test('the times of a card carry the exact time behind them', () => {
  const [fact] = cardFacts(made({ pause }), undefined, NOW, 'Europe/Berlin');
  assert.deepEqual(fact, [
    'Paused until ',
    { moment: { text: '04:04', exact: '2026-01-02 04:04:05 GMT+1', iso: '2026-01-02T03:04:05Z' } },
  ]);
});

test('Demand is a fact for each kind asked, and how many Children run reads with the Cap and the Weight', () => {
  const asked = at('2026-01-02T11:01:00Z');
  const cases: [string, Partial<LiveProject>, string[]][] = [
    [
      'each kind, a failed ask and an unknown count among them',
      {
        demand: {
          recover: { count: null, asked, failed: false },
          research: { count: 4, asked, failed: true },
          work: { count: 2, asked: null, failed: false },
        },
      },
      ['Demand recover: unknown, asked 11:01', 'Demand research: failed, asked 11:01', 'Demand work: 2, asked an unknown time'],
    ],
    ['a Weight and a Cap', { running: 1, weight: 3, cap: 2 }, ['running 1 of Cap 2 · Weight 3']],
    ['a Weight and no Cap', { running: 1, weight: 3 }, ['running 1, no Cap · Weight 3']],
    ['a Weight and no count of running', { running: null, weight: 1 }, ['running 0, no Cap · Weight 1']],
    ['running with no Weight, whatever the Cap', { running: 2, cap: 4 }, ['running 2']],
    ['nothing running and no Weight', { running: 0, cap: 4 }, []],
  ];
  for (const [name, changes, facts] of cases) assert.deepEqual(factsOf(made(changes)), facts, name);
});

test('a time that does not parse shows as the status file wrote it, and reads as unknown only where neither answer has it', () => {
  const unparsed = { made: null, origin: null, ends: null };
  const claim: LiveProject['held'][number] = { cause: 'foreign-claim', issues: [{ kind: 'github', issue: 42 }], history: null, stampedAt: null };
  const cases: [string, Partial<LiveProject>, Partial<ProjectMore>, string[]][] = [
    ['a pause end', { pause: unparsed }, { pauseEnds: 'when it is done' }, ['Paused until when it is done']],
    ['a pause end given by neither', { pause: unparsed }, {}, ['Paused until an unknown time']],
    ['a pause end that Live reads wins', { pause: { ...unparsed, ends: at('2026-01-02T13:30:00Z') } }, { pauseEnds: 'x' }, ['Paused until 13:30']],
    ['a next Trial Child', { backingOff: { failures: 1, nextTrial: null } }, { nextTrial: 'soon' }, ['Backing off after 1 failure; next Trial Child soon']],
    ['no next Trial Child in either answer is a Trial Child running', { backingOff: { failures: 1, nextTrial: null } }, {}, ['Backing off after 1 failure; a Trial Child is running']],
    ['a sweep end', { lastSweep: { ended: null, succeeded: true } }, { lastSweepEnded: 'a while ago' }, ['sweep ok; last ended a while ago, succeeded']],
    [
      'a Demand ask, by its kind',
      { demand: { work: { count: 2, asked: null, failed: false }, recover: { count: 1, asked: null, failed: false } } },
      { demandAsked: { work: 'later', recover: null } },
      ['Demand work: 2, asked later', 'Demand recover: 1, asked an unknown time'],
    ],
    ['a Foreign claim stamp', { held: [claim] }, { held: [{ ...nothingMore, stampedAt: 'yesterday' }] }, ['Held for a Foreign claim on github 42, stamped yesterday.']],
    ['a Foreign claim with no stamp', { held: [claim] }, { held: [nothingMore] }, ['Held for a Foreign claim on github 42.']],
  ];
  for (const [name, changes, more, facts] of cases) assert.deepEqual(factsOf(made(changes), more), facts, name);
});

test('a time as written is plain text, not a moment', () => {
  const [fact] = cardFacts(made({ pause: { made: null, origin: null, ends: null } }), { ...noMore('quiet'), pauseEnds: '<b>soon</b>' }, NOW, 'UTC');
  assert.deepEqual(fact, ['Paused until ', '<b>soon</b>']);
});

test('blockers, held on route, Children of an older build and the build read as facts', () => {
  const blocker = { issue: '7', blocker: 'other#9', project: 'other', state: 'unreadable' };
  const cases: [string, Partial<LiveProject>, Partial<ProjectMore>, string[]][] = [
    ['a blocker with its owner and the launcher\'s error', { externalBlockers: [blocker] }, { blockerErrors: ['launcher failed'] }, ['7 blocked by other#9 (other), unreadable: launcher failed']],
    ['a blocker with no owner and no error', { externalBlockers: [{ ...blocker, project: null, state: 'open' }] }, { blockerErrors: [null] }, ['7 blocked by other#9, open']],
    ['a blocker whose error was not fetched', { externalBlockers: [blocker] }, {}, ['7 blocked by other#9 (other), unreadable']],
    ['held on route', { heldOnRoute: 2 }, {}, ['2 held on route']],
    ['none held on route', { heldOnRoute: 0 }, {}, []],
    ['an older build, a Child with no number', { olderBuildChildren: [{ child: 5, slot: 1, build: '/nix/store/old' }, { child: null, slot: null, build: 'b' }] }, {}, ['Child 5 runs an older build: /nix/store/old', 'Child 0 runs an older build: b']],
    ['a pin shows its first 12 characters', { pin: '0123456789abcdef' }, {}, ['Pin 0123456789ab']],
    ['a short pin shows whole', { pin: 'abc' }, {}, ['Pin abc']],
    ['the Spindrift version', { spindriftVersion: '1.4.2' }, {}, ['spindrift 1.4.2']],
    ['a pin and the version on one line', { pin: 'abc', spindriftVersion: '1.4.2' }, {}, ['Pin abc · spindrift 1.4.2']],
  ];
  for (const [name, changes, more, facts] of cases) assert.deepEqual(factsOf(made(changes), more), facts, name);
});

test('a pin is cut by characters, not bytes, and the full value is on hover', () => {
  const pin = 'é'.repeat(13);
  const [fact] = cardFacts(made({ pin }), undefined, NOW, 'UTC');
  assert.deepEqual(fact, ['Pin ', { code: 'é'.repeat(12), title: pin }]);
});

// Ported from the unit tests of settings.rs, which still serves the page with actions on.
const span = (start: string, end: string, days: string[] | null = null) => ({ start, end, days });

test('an awake span is told by its days and times', () => {
  const cases: [string, ReturnType<typeof span>, string][] = [
    ['a day list', span('09:00', '17:30', ['mon', 'tue', 'fri']), 'on Mon, Tue and Fri from 09:00 to 17:30'],
    ['two days', span('09:00', '17:30', ['sat', 'sun']), 'on Sat and Sun from 09:00 to 17:30'],
    ['one day', span('09:00', '17:30', ['wed']), 'on Wed from 09:00 to 17:30'],
    ['no days listed is every day', span('09:00', '17:30'), 'every day from 09:00 to 17:30'],
    ['an empty day list', span('09:00', '17:30', []), 'on no day from 09:00 to 17:30'],
    ['across midnight', span('22:00', '06:00'), 'every day from 22:00 to 06:00 the next day'],
    ['ending where it starts', span('08:00', '08:00', ['mon']), 'on Mon for 24 hours from 08:00'],
  ];
  for (const [name, given, phrase] of cases) assert.equal(spanPhrase(given), phrase, name);
});

const FLAKE = 'set in your Configuration flake, so change';
const settingsOf = (changes: Partial<LiveProject>) => projectSettings(made({ name: 'd', enabled: true, ...changes }));

test('an enabled Project says its Cap, Weight and awake spans, and the flake text that sets them', () => {
  const one = settingsOf({ cap: 1 });
  assert.match(one?.sentence ?? '', /may run up to 1 Child at once/);
  assert.match(one?.snippet ?? '', /cap = 1;/);
  const none = settingsOf({ cap: null });
  assert.match(none?.sentence ?? '', /may run as many Children as the Pool allows/);
  assert.match(none?.snippet ?? '', /cap = null;/);
  assert.match(settingsOf({ cap: 5 })?.sentence ?? '', /may run up to 5 Children at once/);
});

test('an unknown Weight or window is left out', () => {
  const unknown = settingsOf({ weight: null, awakeWindow: null });
  assert.equal(unknown?.sentence, `d is enabled. It may run as many Children as the Pool allows. These are ${FLAKE} them there and Apply.`);
  assert.ok(!/weight|awakeWindow/.test(unknown?.snippet ?? ''));
});

test('an empty window is awake whenever the host is, and several spans are joined with and', () => {
  const empty = settingsOf({ weight: 2, awakeWindow: [] });
  assert.match(
    empty?.sentence ?? '',
    /It has Weight 2 when Projects compete for Slots\. It has no Awake window of its own, so it is awake whenever the host is\./,
  );
  assert.match(empty?.snippet ?? '', /\n {2}awakeWindow = \[ \];\n/);
  const several = settingsOf({ weight: 1, awakeWindow: [span('09:00', '10:00'), span('11:00', '12:00', ['sun'])] });
  assert.match(
    several?.sentence ?? '',
    /is awake only every day from 09:00 to 10:00, and on Sun from 11:00 to 12:00, inside the host's Awake window\./,
  );
});

test('the snippet lays out the spans as the flake takes them', () => {
  const given = settingsOf({
    name: 'demo',
    weight: 3,
    cap: 2,
    awakeWindow: [span('09:00', '17:30', ['mon', 'tue', 'fri']), span('22:00', '06:00')],
  });
  assert.equal(
    given?.snippet,
    'projects.demo = {\n  enabled = true;\n  weight = 3;\n  cap = 2;\n  awakeWindow = [\n    { start = "09:00"; end = "17:30"; days = [ "mon" "tue" "fri" ]; }\n    { start = "22:00"; end = "06:00"; }\n  ];\n};',
  );
});

test('a disabled Project is turned off, one of unknown enabled has no settings, and the Pool counts its Slots', () => {
  const off = projectSettings(made({ name: 'my.proj', enabled: false }));
  assert.equal(off?.sentence, `my.proj is turned off: Katabatic does not evaluate, build or check it. It is ${FLAKE} it there and Apply.`);
  assert.equal(off?.snippet, 'projects."my.proj".enabled = false;');
  assert.equal(projectSettings(made({ enabled: null })), null);
  assert.equal(poolSettings(1).sentence, `The Pool is 1 Slot, shared by every Project. It is ${FLAKE} it there and Apply.`);
  assert.match(poolSettings(4).sentence, /The Pool is 4 Slots, shared/);
  assert.equal(poolSettings(4).snippet, 'pool.size = 4;');
});

test('a name that is not an identifier is a quoted attribute', () => {
  const cases: [string, string][] = [
    ['demo', 'projects.demo'],
    ["_a'b-c9", "projects._a'b-c9"],
    ['my.proj', 'projects."my.proj"'],
    ['9lives', 'projects."9lives"'],
    ['', 'projects.""'],
    ['if', 'projects."if"'],
    ['a\\b"c${d}', 'projects."a\\\\b\\"c\\${d}"'],
    ['a$b', 'projects."a$b"'],
    ['a\nb\tc\rd', 'projects."a\\nb\\tc\\rd"'],
  ];
  for (const [name, path] of cases) assert.equal(attrPath(name), path, name);
});

const goldenView = (query = '', changes: (live: any) => void = () => {}) => {
  const live = fixture('live') as any;
  changes(live);
  return projectsView(decodeLive(live), decodeProjects(fixture('projects')), parseQuery(query), NOW, 'UTC');
};

test('the page is the Pool block and a card for each Project, from the golden answers', () => {
  const view = goldenView();
  assert.ok(view.kind === 'cards');
  assert.equal(view.heading, 'Projects');
  assert.deepEqual(view.pool, poolSettings(3));
  assert.deepEqual(
    view.cards.map((card) => [card.name, card.state.word, card.state.tone]),
    [
      ['quiet', 'idle', 'muted'],
      ['held', 'disabled', 'muted'],
      ['napping', 'Paused', 'warning'],
      ['partial', 'Paused', 'warning'],
      ['busy', 'Backing off', 'failure'],
      ['odd', 'Paused', 'warning'],
    ],
  );
  const [quietCard, disabled, , , busy, odd] = view.cards;
  // A bare enabled Project has no facts, and a disabled one lists none whatever else it holds.
  assert.deepEqual(quietCard?.facts, []);
  assert.deepEqual(disabled?.facts, []);
  assert.deepEqual(busy?.facts.map(said), [
    'Backing off after 2 failures; next Trial Child 03:10',
    'probe failing, every 60s',
    'sweep failing; last ended 03:00, failed',
    'Demand research: failed, asked 03:02',
    'Demand work: 4, asked 03:01',
    'running 1 of Cap 2 · Weight 3',
    '7 blocked by other#9 (other), unreadable: launcher failed',
    '2 held on route',
    'Child 5 runs an older build: /nix/store/old-katabatic',
    'Pin 0123456789ab · spindrift 1.4.2',
  ]);
  assert.deepEqual(odd?.facts.map(said), ['from-the-future', 'unknown cause', 'Paused until Fri 1 Jan 00:00']);
  assert.equal(busy?.settings?.snippet.split('\n')[0], 'projects.busy = {');
});

test('every card offers check now, and try again only while its Project is backing off, whatever its state word says', () => {
  const view = goldenView();
  assert.ok(view.kind === 'cards');
  assert.deepEqual(
    view.cards.map((card) => [card.name, card.requests]),
    [['quiet', ['check-now']], ['held', ['check-now']], ['napping', ['check-now']], ['partial', ['check-now']], ['busy', ['check-now', 'try-again']], ['odd', ['check-now']]],
  );
});

test('a card is anchored, coloured and linked only for a plain name, and the links keep the settings', () => {
  const [card] = (goldenView('?look=nord&theme=dark&live=off&project=x&before=y') as { cards: any[] }).cards;
  assert.equal(card.id, 'quiet');
  assert.equal(card.colour, paletteSlot('quiet'));
  assert.deepEqual(card.links, {
    history: { text: 'History', href: '/?look=nord&theme=dark&live=off&project=quiet' },
    events: { text: 'Events', href: '/events?look=nord&theme=dark&live=off&project=quiet' },
  });
  const odd = (goldenView('', (live) => (live.projects[0].name = 'a b')) as { cards: any[] }).cards[0];
  assert.deepEqual([odd.name, odd.id, odd.links], ['a b', null, null]);
  assert.deepEqual((goldenView() as { cards: any[] }).cards[0].links.history, { text: 'History', href: '/?project=quiet' });
});

test('a status file that is missing or cannot be read says so in place of the cards', () => {
  const cases: [string, string][] = [
    ['missing', 'No status file in this State root; Katabatic may not have run yet.'],
    ['unreadable', 'The status file cannot be read.'],
    ['not-json', 'The status file is not valid JSON, so it is not interpreted.'],
  ];
  for (const [why, message] of cases) {
    assert.deepEqual(goldenView('', (live) => (live.status = { unreadable: why })), { kind: 'no-status', heading: 'Projects', message, raw: null }, why);
  }
});

const noStatus = (unreadable: string, unread: unknown, projects: unknown[] = []) => {
  const live = fixture('live') as any;
  live.status = { unreadable };
  return projectsView(decodeLive(live), decodeProjects({ projects, unread }), parseQuery(''), NOW, 'UTC');
};

test('a status file that cannot be read says why, as the server-rendered page does', () => {
  assert.deepEqual(noStatus('unreadable', { why: 'Permission denied (os error 13)', text: null }), {
    kind: 'no-status',
    heading: 'Projects',
    message: 'The status file cannot be read: Permission denied (os error 13)',
    raw: null,
  });
});

test('a status file that is not JSON is shown raw, with its text, as the server-rendered page does', () => {
  assert.deepEqual(noStatus('not-json', { why: 'It is not valid JSON (EOF).', text: '{"at":<b>' }), {
    kind: 'no-status',
    heading: 'Projects',
    message: 'The status file is shown raw, not interpreted. It is not valid JSON (EOF).',
    raw: '{"at":<b>',
  });
});

test('a missing status file is worded the same whatever the Projects answer holds', () => {
  const view = noStatus('missing', { why: 'x', text: null });
  assert.equal((view as { message: string }).message, 'No status file in this State root; Katabatic may not have run yet.');
});

test('the facts Live leaves out are joined by Project name, and a Project they lack is worded without them', () => {
  const live = decodeLive(fixture('live'));
  const more = decodeProjects(fixture('projects'));
  const reversed = { projects: [...more.projects].reverse(), unread: null };
  const odd = (view: ReturnType<typeof projectsView>) => (view as { cards: ProjectCard[] }).cards.find((card) => card.name === 'odd');
  const query = parseQuery('');
  assert.deepEqual(odd(projectsView(live, reversed, query, NOW, 'UTC'))?.facts.map(said).slice(0, 2), ['from-the-future', 'unknown cause']);
  assert.deepEqual(odd(projectsView(live, { projects: [], unread: null }, query, NOW, 'UTC'))?.facts.map(said).slice(0, 2), ['from-the-future', 'unknown cause']);
});

test('the Copy button says Copy, then Copied for a moment, as the old page did', () => {
  assert.deepEqual(COPY, { idle: 'Copy', done: 'Copied', doneForMs: 1500 });
});

test('a card offers resume while its Project is Paused, pause otherwise, and neither when it is disabled', () => {
  const view = goldenView();
  assert.ok(view.kind === 'cards');
  assert.deepEqual(
    view.cards.map((card) => [card.name, card.pause]),
    [['quiet', 'pause'], ['held', null], ['napping', 'resume'], ['partial', 'resume'], ['busy', 'pause'], ['odd', 'resume']],
  );
});
