import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { pageNow } from '../data/clock.ts';
import { decodeLive, type Live } from './live.ts';
import { holderChanged, ledgerView } from './ledger.ts';
import { paletteSlot } from './events-page.ts';
import { parseQuery } from './query.ts';

const fixture = (name: string): any =>
  JSON.parse(readFileSync(new URL(`../../../../../tests/fixtures/dashboard-api/${name}.json`, import.meta.url), 'utf8'));

const NOW = 1767405600 + 300;
const query = parseQuery('');

/** The golden Live with `over` laid over it. */
const liveOf = (over: object = {}): Live => decodeLive({ ...fixture('live'), ...over });

const holder = (slot: number, project = 'demo', over: object = {}) => ({
  project,
  child: slot + 1,
  id: `01945f2c-0000-7000-8000-0000000000${String(slot).padStart(2, '0')}`,
  issue: null,
  source: null,
  leftover: false,
  ...over,
});
const busy = (slot: number, project = 'demo', over: object = {}) => ({ slot, state: 'busy', holder: holder(slot, project, over) });
const idle = (slot: number) => ({ slot, state: 'idle', holder: null });
const poolOf = (size: number | null, slots: object[]) => ({ size, slots, startingTurn: null });

/** A Live whose Pool is `slots`, with no Children to say more of them. */
const withSlots = (size: number | null, slots: object[], over: object = {}): Live =>
  liveOf({ pool: poolOf(size, slots), children: [], ...over });

const statusOf = (live: Live, now = NOW) => {
  const view = ledgerView(live, query, now, 'UTC');
  assert.equal(view.status.kind, 'status');
  return view.status as Extract<typeof view.status, { kind: 'status' }>;
};
const headlineOf = (live: Live): string => statusOf(live).headline;

// the_headline_counts_the_busy_slots_in_words
test('the headline counts the busy Slots in words', () => {
  const slots = [busy(0), idle(1), busy(2), busy(3), idle(4), idle(5)];
  assert.equal(headlineOf(withSlots(6, slots)), 'Three of six slots in use.');
});

// the_headline_says_all_when_no_slot_is_busy
test('the headline says all when no Slot is busy', () => {
  assert.equal(headlineOf(withSlots(6, [0, 1, 2, 3, 4, 5].map(idle))), 'All six slots are free.');
});

// a_pool_above_twelve_is_counted_in_digits
test('a Pool above twelve is counted in digits', () => {
  const slots = [...Array.from({ length: 13 }, (_, at) => busy(at)), idle(13)];
  assert.equal(headlineOf(withSlots(14, slots)), '13 of 14 slots in use.');
  assert.equal(headlineOf(withSlots(13, Array.from({ length: 13 }, (_, at) => idle(at)))), 'All 13 slots are free.');
});

// a_pool_of_one_uses_the_same_sentences
test('a Pool of one uses the same sentences', () => {
  assert.equal(headlineOf(withSlots(1, [busy(0)])), 'One of one slots in use.');
  assert.equal(headlineOf(withSlots(1, [idle(0)])), 'All one slots are free.');
});

// a_missing_status_file_is_said_so_with_a_200_and_no_ledger
test('a status file that is not there is said so in place of the Ledger', () => {
  const none = (word: string) => ledgerView(liveOf({ status: { unreadable: word }, pool: null, children: [], projects: [] }), query, NOW, 'UTC').status;
  assert.deepEqual(none('missing'), { kind: 'no-status', message: 'No status file in this State root; Katabatic may not have run yet.' });
  assert.deepEqual(none('unreadable'), { kind: 'no-status', message: 'The status file cannot be read.' });
  assert.deepEqual(none('not-json'), { kind: 'no-status', message: 'The status file is not valid JSON, so it is not interpreted.' });
});

const childOf = (slot: number, project: string, kind: string | null, issue: number | null, over: object = {}) => ({
  ...holder(slot, project, { issue }),
  slot,
  kind,
  startedAt: null,
  phase: null,
  building: false,
  ciWait: null,
  waiting: null,
  peek: null,
  ...over,
});

// each_slot_gets_a_card_naming_its_project_issue_and_kind, an_occupied_slot_has_its_project_in_bold_and_its_work_on_a_second_line
test('each Slot is a card naming its Project, issue and kind, or says free', () => {
  const live = withSlots(3, [busy(0, 'demo', { issue: 42 }), idle(1), busy(2, 'other')], {
    children: [childOf(0, 'demo', 'work', 42), childOf(2, 'other', 'research', null)],
  });
  assert.deepEqual(statusOf(live).slots.items, [
    { key: '0', holder: { child: 1, id: '01945f2c-0000-7000-8000-000000000000', leftover: false }, kind: 'busy', project: { name: 'demo', colour: paletteSlot('demo') }, work: '#42 · work', open: '/?open=01945f2c-0000-7000-8000-000000000000' },
    { key: '1', kind: 'free', text: 'free' },
    { key: '2', holder: { child: 3, id: '01945f2c-0000-7000-8000-000000000002', leftover: false }, kind: 'busy', project: { name: 'other', colour: paletteSlot('other') }, work: 'claiming · research', open: '/?open=01945f2c-0000-7000-8000-000000000002' },
  ]);
});

test("a Slot card names its holder: the Child's number and id, or nothing when free", () => {
  const live = withSlots(2, [busy(0), idle(1)], { children: [childOf(0, 'demo', 'work', 1)] });
  assert.deepEqual(
    statusOf(live).slots.items.map((item) => ('holder' in item ? item.holder : null)),
    [{ child: 1, id: '01945f2c-0000-7000-8000-000000000000', leftover: false }, null],
  );
  const unread = withSlots(1, [busy(0, 'demo', { id: null })], { children: [childOf(0, 'demo', 'work', 1, { id: null })] });
  const item = statusOf(unread).slots.items[0];
  assert.deepEqual(item.kind === 'busy' ? item.holder : null, { child: 1, id: null, leftover: false });
});

test('a Slot card changes holder when its kind, or a known Child number or id, changes', () => {
  const free = statusOf(withSlots(1, [idle(0)])).slots.items[0];
  const child = (number: number, id: string | null, leftover = false) => {
    const over = { child: number, id, leftover };
    const live = withSlots(1, [busy(0, 'demo', over)], { children: [childOf(0, 'demo', 'work', 1, over)] });
    return statusOf(live).slots.items[0];
  };
  const a = child(1, 'a');
  assert.equal(holderChanged(free, a), true);
  assert.equal(holderChanged(a, free), true);
  // A handover before the new Child's id reads.
  assert.equal(holderChanged(a, child(2, null)), true);
  assert.equal(holderChanged(child(2, null), child(2, 'b')), false);
  assert.equal(holderChanged(a, child(1, null)), false);
  assert.equal(holderChanged(child(1, null), a), false);
  // A new Katabatic's Child reusing the number.
  assert.equal(holderChanged(a, child(1, 'b')), true);
  assert.equal(holderChanged(a, a), false);
  assert.equal(holderChanged(free, free), false);
  // A leftover's handover to a new Katabatic's Child of the same number, before its id reads.
  assert.equal(holderChanged(child(1, 'a', true), child(1, null)), true);
  // A live Child turning leftover on a restart is the same Child.
  assert.equal(holderChanged(a, child(1, 'a', true)), false);
});

// a_leftover_holds_its_slot_and_shows_its_issue_even_when_a_live_child_shares_its_id, the_fixture_leftover_shows_its_issue_in_its_slot
test('a leftover holds its Slot and shows its issue, with no kind', () => {
  const live = withSlots(2, [busy(0, 'demo', { issue: 17, leftover: true }), busy(1, 'demo', { leftover: true })], {
    children: [childOf(0, 'demo', 'work', 17, { leftover: true }), childOf(1, 'demo', null, null, { leftover: true })],
  });
  assert.deepEqual(
    statusOf(live).slots.items.map((item) => (item.kind === 'busy' ? item.work : item.text)),
    ['#17', 'claiming'],
  );
});

test('a Slot whose Child id cannot go in an address has no link', () => {
  const live = withSlots(2, [busy(0, 'demo', { id: 'a/b' }), busy(1, 'demo', { id: null })], {
    children: [childOf(0, 'demo', 'work', 1, { id: 'a/b' }), childOf(1, 'demo', 'work', 1, { id: null })],
  });
  assert.deepEqual(
    statusOf(live).slots.items.map((item) => (item.kind === 'busy' ? item.open : 'free')),
    [null, null],
  );
});

// the_slot_strip_carries_the_width_of_its_widest_card_in_ch, an_all_free_pool_still_sets_the_slot_width_to_the_free_card
test('the Slots carry the width of the widest card in ch', () => {
  // Bold name "twenty-char-project!" = 20.6ch * 1.15 = 23.69, so 24ch; "#42 · research" is 15.4ch.
  const live = withSlots(3, [busy(0, 'twenty-char-project!'), idle(1), busy(2, 'demo')], {
    children: [childOf(0, 'twenty-char-project!', 'research', 42), childOf(2, 'demo', 'work', 7)],
  });
  assert.equal(statusOf(live).slots.width, 24);
  // "free" alone is 3.9ch.
  assert.equal(statusOf(withSlots(2, [idle(0), idle(1)])).slots.width, 4);
});

// a_name_of_wide_glyphs_sets_the_slot_width_from_their_widths, a_name_of_symbols_..., a_cjk_name_...
test('a name of wide glyphs sets the width from their widths', () => {
  const widthOf = (project: string): number => statusOf(withSlots(1, [busy(0, project)], { children: [childOf(0, project, 'work', 1)] })).slots.width;
  // 20 glyphs of M/W at 1.8ch = 36ch, times 1.15 is 41.4.
  assert.equal(widthOf('MMMMWWWWMMMMWWWWMMMM'), 42);
  // 10 symbols at 1.4ch = 14ch, times 1.15 is 16.1.
  assert.equal(widthOf('++++++++++'), 17);
  // 9 characters at 2.0ch = 18ch, times 1.15 is 20.7.
  assert.equal(widthOf('日本語プロジェクト'), 21);
});

// the_slot_width_counts_the_pass_text, a_slot_card_numbers_a_fix_pass_and_words_a_conflict_resolve, ...
test('a Slot card names the pass after the issue and kind, and the width counts it', () => {
  const phased = (phase: string | null, over: object = {}): Live =>
    withSlots(1, [busy(0, 'demo', { issue: 10 })], { children: [childOf(0, 'demo', 'work', 10, { phase, ...over })] });
  const line = (live: Live): string | undefined => statusOf(live).slots.items.map((item) => (item.kind === 'busy' ? item.work : item.text))[0];
  assert.equal(line(phased('fix-pass-2')), '#10 · work · fix pass 2');
  // "#10 · work · fix pass 2" is 25.4ch at the glyph bounds.
  assert.equal(statusOf(phased('fix-pass-2')).slots.width, 26);
  assert.equal(line(phased('initial')), '#10 · work · initial pass');
  assert.equal(line(phased('conflict-resolve')), '#10 · work · resolving conflicts');
  // A phase this build does not know is as reported; a digit-less or mixed fix pass is one too.
  for (const unknown of ['fix-pass-', 'fix-pass-x', 'fix-pass-1a', 'fix-pass--1', 'something-new']) assert.equal(line(phased(unknown)), `#10 · work · ${unknown}`);
  assert.equal(line(phased(null)), '#10 · work');
  assert.equal(line(phased('recover')), '#10 · work');
});

// a_slot_card_says_a_claiming_child_is_building_its_box_image, a_slot_card_says_waiting_on_ci_after_the_pass,
// a_slot_card_with_no_pass_still_says_waiting_on_ci, the_slot_width_counts_the_waiting_on_ci_text,
// a_finished_build_or_a_first_box_takes_the_building_words_off_both_cards, a_slot_card_of_a_recover_child_or_one_with_no_box_names_no_pass
test('a Slot card says building the Box image in the pass place, and waiting on CI last', () => {
  const lineOf = (over: object, issue: number | null = 10, kind: string | null = 'work'): string | undefined => {
    const live = withSlots(1, [busy(0, 'demo', { issue })], { children: [childOf(0, 'demo', kind, issue, over)] });
    return statusOf(live).slots.items.map((item) => (item.kind === 'busy' ? item.work : item.text))[0];
  };
  assert.equal(lineOf({ building: true }, null), 'claiming · work · building its Box image');
  // A build after the Child claimed takes the pass's place until it ends.
  assert.equal(lineOf({ building: true, phase: 'initial' }), '#10 · work · building its Box image');
  // A recover Child runs no pass but builds an image like any other.
  assert.equal(lineOf({ building: true }, 10, 'recover'), '#10 · recover · building its Box image');
  assert.equal(lineOf({ phase: 'initial' }, 10, 'recover'), '#10 · recover');
  assert.equal(lineOf({ phase: 'fix-pass-1', ciWait: { pr: 41, run: 907 } }), '#10 · work · fix pass 1 · waiting on CI');
  assert.equal(lineOf({ ciWait: { pr: null, run: null } }), '#10 · work · waiting on CI');
  const waiting = withSlots(1, [busy(0, 'demo', { issue: 10 })], { children: [childOf(0, 'demo', 'work', 10, { phase: 'fix-pass-2', ciWait: { pr: 41, run: null } })] });
  // "#10 · work · fix pass 2 · waiting on CI" is at least as wide as its characters.
  assert.ok(statusOf(waiting).slots.width >= '#10 · work · fix pass 2 · waiting on CI'.length);
});

const runningOf = (live: Live) => statusOf(live).running;

// running_says_plainly_that_nothing_is_running_when_no_slot_is_busy
test('Running says plainly that nothing is running when no Slot is busy', () => {
  const running = runningOf(withSlots(2, [idle(0), idle(1)]));
  assert.deepEqual(running, { cards: [], empty: 'Nothing is running.', unavailable: null });
});

// running_is_ordered_by_start_oldest_first
test('Running orders the busy Slots by start, oldest first, and keeps Slot order for the rest', () => {
  const live = withSlots(5, [busy(0), busy(1), idle(2), busy(3), busy(4)], {
    children: [
      childOf(0, 'a', 'work', 1, { startedAt: NOW - 100 }),
      childOf(1, 'b', 'work', 2, { startedAt: null }),
      childOf(3, 'c', 'work', 3, { startedAt: NOW - 900 }),
      childOf(4, 'd', 'work', 4, { startedAt: null }),
    ],
  });
  assert.deepEqual(runningOf(live).cards.map((card) => card.issue.text), ['#3', '#1', '#2', '#4']);
  assert.equal(runningOf(live).empty, null);
});

const cardOf = (child: object, project = 'busy', now = NOW): ReturnType<typeof runningOf>['cards'][number] | undefined => {
  const live = withSlots(1, [busy(0, project, { issue: 212 })], { children: [{ ...childOf(0, project, 'work', 212), ...child }] });
  return statusOf(live, now).running.cards[0];
};

// a_card_says_how_long_ago_its_child_started, a_running_card_carries_the_epoch_second_it_started,
// a_live_child_with_no_events_falls_back_to_the_start_its_status_record_gives
test('a Running card says how long its Child has run, and the instant behind it', () => {
  const card = cardOf({ startedAt: NOW - 300 });
  assert.equal(card?.since?.text, '5m');
  assert.equal(card?.since?.moment.iso, new Date((NOW - 300) * 1000).toISOString().replace('.000Z', 'Z'));
  // A start in the future (a clock set back) is as recent as one can be.
  assert.equal(cardOf({ startedAt: NOW + 3600 })?.since?.text, '0s');
  assert.equal(cardOf({ startedAt: null })?.since, null);
});

test('a Running card never shows a fraction of a second, whatever moment the page is drawn at', () => {
  const started = 1767405600;
  const drawn = pageNow(() => (started + 7) * 1000 + 318);
  assert.equal(cardOf({ startedAt: started }, 'busy', drawn)?.since?.text, '7s');
});

// a_running_card_says_waiting_on_ci_after_the_pass_and_links_the_run, a_running_card_links_the_pr_while_no_run_is_known,
// a_running_card_links_no_url_that_is_not_http, neither_card_says_waiting_on_ci_once_the_next_box_starts
test('a Running card says waiting on CI, linking the run, else the pull request, on a GitHub Tracker', () => {
  const repository = 'https://github.com/owner/repo';
  assert.deepEqual(cardOf({ ciWait: { pr: 7, run: 9 } })?.ci, { text: 'waiting on CI', href: `${repository}/actions/runs/9` });
  assert.deepEqual(cardOf({ ciWait: { pr: 7, run: null } })?.ci, { text: 'waiting on CI', href: `${repository}/pull/7` });
  assert.deepEqual(cardOf({ ciWait: { pr: null, run: null } })?.ci, { text: 'waiting on CI', href: null });
  // Live names the numbers only, so a Project with no GitHub Tracker has nothing to link to.
  assert.deepEqual(cardOf({ ciWait: { pr: 7, run: 9 } }, 'quiet')?.ci, { text: 'waiting on CI', href: null });
  assert.equal(cardOf({ ciWait: null })?.ci, null);
});

// a_github_projects_child_links_its_issue_and_another_trackers_does_not
test('a GitHub Project\'s Child links its issue, and another Tracker\'s does not', () => {
  assert.deepEqual(cardOf({})?.issue, { text: '#212', href: 'https://github.com/owner/repo/issues/212' });
  assert.deepEqual(cardOf({}, 'quiet')?.issue, { text: '#212', href: null });
});

// a_running_card_chip_shows_the_phase_of_its_latest_box_started, a_running_card_chip_says_the_child_is_building_its_box_image
test('a Running card carries the kind and the chip', () => {
  const card = cardOf({ phase: 'fix-pass-3' });
  assert.equal(card?.kind, 'work');
  assert.equal(card?.progress, 'fix pass 3');
  assert.equal(cardOf({ building: true, phase: 'initial' })?.progress, 'building its Box image');
  assert.equal(cardOf({ phase: null })?.progress, null);
});

const CHILD_ID = '01945f2c-0000-7000-8000-000000000000';
const cardAt = (search: string, id = CHILD_ID) => {
  const live = withSlots(1, [busy(0, 'busy', { id })], { children: [{ ...childOf(0, 'busy', 'work', 212), id }] });
  const view = ledgerView(live, parseQuery(search), NOW, 'UTC');
  assert.equal(view.status.kind, 'status');
  return (view.status as Extract<typeof view.status, { kind: 'status' }>).running.cards[0];
};

test('a Running card opens its logs on the Ledger, keeping the query but the tab, and closes them without open and tab', () => {
  assert.deepEqual(cardAt('?look=x&tab=2&live=off')?.log, { text: 'Open Child log', href: `/?look=x&live=off&open=${CHILD_ID}`, shown: false });
  assert.deepEqual(cardAt(`?look=x&open=${CHILD_ID}&tab=2`)?.log, { text: 'Close Child log', href: '/?look=x', shown: true });
  assert.deepEqual(cardAt(`?open=${CHILD_ID}`)?.log, { text: 'Close Child log', href: '/', shown: true });
});

test('an open naming another Child, or a Child whose id is not plain, opens nothing', () => {
  assert.equal(cardAt('?open=other')?.log?.shown, false);
  assert.equal(cardAt('?open=a/b', 'a/b')?.log, null);
});

test('a busy Slot card opens its Child on the Ledger, keeping the query but the tab', () => {
  const slotAt = (search: string) => {
    const live = withSlots(1, [busy(0, 'busy', { id: CHILD_ID })], { children: [{ ...childOf(0, 'busy', 'work', 212), id: CHILD_ID }] });
    const view = ledgerView(live, parseQuery(search), NOW, 'UTC');
    const item = (view.status as Extract<typeof view.status, { kind: 'status' }>).slots.items[0];
    return item?.kind === 'busy' ? item.open : undefined;
  };
  assert.equal(slotAt('?look=x&tab=2&live=off'), `/?look=x&live=off&open=${CHILD_ID}`);
  assert.equal(slotAt(''), `/?open=${CHILD_ID}`);
});

// a_card_peeks_at_the_last_three_lines_of_its_child_log, a_child_with_no_child_log_has_no_peek
test('a Running card carries its Child log peek as the lines it is, and none when Live gives none', () => {
  assert.equal(cardOf({ peek: 'three\nfour\nfive' })?.peek, 'three\nfour\nfive');
  assert.equal(cardOf({ peek: null })?.peek, null);
});

test('a Running card says it is waiting out a limit, and when the limit resets', () => {
  const reset = Date.parse('2026-01-03T09:05:00Z') / 1000;
  assert.equal(cardOf({ waiting: { reset } })?.waiting, 'waiting out a limit, resets 09:05');
  assert.equal(cardOf({ waiting: { reset: null } })?.waiting, 'waiting out a limit');
  assert.equal(cardOf({ waiting: null })?.waiting, null);
});

// running_has_a_card_per_busy_slot... with the Events database unavailable: the cards hold what the status file gives, and the page says why
test('Running explains an unavailable Events database below its cards, and not in place of "Nothing is running."', () => {
  const events = { unavailable: 'unopenable' };
  const busyLive = withSlots(1, [busy(0)], { events, children: [childOf(0, 'demo', 'work', 1)] });
  assert.deepEqual(runningOf(busyLive).unavailable, ['The Events database cannot be opened.']);
  assert.equal(runningOf(busyLive).cards.length, 1);
  assert.deepEqual(runningOf(withSlots(1, [idle(0)], { events })), { cards: [], empty: 'Nothing is running.', unavailable: null });
});

const linesOf = (live: Live, search = '') => {
  const view = ledgerView(live, parseQuery(search), NOW, 'UTC');
  assert.equal(view.status.kind, 'status');
  return (view.status as Extract<typeof view.status, { kind: 'status' }>).projects;
};

// a_project_says_the_first_word_that_holds, a_plain_project_links_to_its_card_keeping_only_the_settings, a_projects_colour_stays_the_same_when_another_project_is_added
test('a Project line names the Project, its state word and its colour, linked to its card with only the settings', () => {
  const lines = linesOf(liveOf(), '?look=x&open=y&tz=3');
  assert.deepEqual(
    lines.map((line) => [line.name, line.state.word, line.state.tone]),
    [['quiet', 'idle', 'muted'], ['held', 'disabled', 'muted'], ['napping', 'Paused', 'warning'], ['partial', 'Paused', 'warning'], ['busy', 'Backing off', 'failure'], ['odd', 'Paused', 'warning']],
  );
  assert.equal(lines[0]?.href, '/projects?look=x#quiet');
  assert.equal(lines[0]?.colour, paletteSlot('quiet'));
  assert.equal(linesOf(liveOf(), '')[0]?.href, '/projects#quiet');
});

test('a Project whose name a link cannot carry has no link', () => {
  const live = liveOf();
  const odd = { ...fixture('live').projects[0], name: 'my project' };
  assert.equal(linesOf(decodeLive({ ...fixture('live'), projects: [odd] }))[0]?.href, null);
  assert.equal(live.projects.length, 6);
});

// a_paused_project... shows its end only while the word is Paused
test('a Paused Project line says until when, and a disabled or asleep one shows no end', () => {
  const lines = linesOf(liveOf());
  const until = lines.map((line) => line.until?.text ?? null);
  // 2100-01-01 is far from now, so the date shows with the clock.
  assert.deepEqual(until, [null, null, 'Fri 1 Jan 00:00', 'Fri 1 Jan 00:00', null, 'Fri 1 Jan 00:00']);
  assert.equal(lines[2]?.until?.moment?.iso, '2100-01-01T00:00:00Z');
  const unknown = { ...fixture('live').projects[2], pause: { made: null, origin: null, ends: null } };
  assert.deepEqual(linesOf(decodeLive({ ...fixture('live'), projects: [unknown] }))[0]?.until, { text: 'an unknown time', moment: null });
});

// Half-hour aligned, as the server's buckets are: 2026-01-01T00:00:00Z.
const FIRST = 1767225600;
const bucketsOf = (segments: (Array<[string, number]> | null)[]) =>
  segments.map((one, at) => ({ start: FIRST + at * 1800, segments: one === null ? null : one.map(([project, value]) => ({ project, value })) }));
const usageOf = (segments: (Array<[string, number]> | null)[], summary: object | null, size: number | null = 4, zone = 'UTC') => {
  const live = liveOf({
    pool: poolOf(size, []),
    children: [],
    usage: { bucketSeconds: 1800, buckets: bucketsOf(segments), summary },
  });
  const view = ledgerView(live, query, NOW, zone).usage;
  assert.equal(view.kind, 'usage');
  return view as Extract<typeof view, { kind: 'usage' }>;
};
/** 48 half hours, `first` being the oldest; the rest are empty with data. */
const day = (first: Array<[string, number]> | null, second: Array<[string, number]> | null = []) => [first, second, ...Array.from({ length: 46 }, () => [] as Array<[string, number]>)];

// labels_shift_to_the_offset_while_buckets_stay_on_utc_half_hours, values_show_one_decimal
test('the Last 24 hours says its busiest half hour and average, a bar per half hour, and an axis', () => {
  const buckets = day([['alpha', 1.5], ['beta', 0.04]]);
  const usage = usageOf(buckets, { busiest: 0, total: 1.54, mean: 0.0325 });
  assert.equal(usage.summary, 'busiest half hour 00:00–00:30, 1.5 · average 0.0 Slots');
  assert.equal(usage.bars.length, 48);
  assert.equal(usage.bars[0]?.label, '00:00–00:30: 1.5 busy Slots (alpha 1.5, beta 0.0)');
  assert.equal(usage.bars[1]?.label, '00:30–01:00: 0.0 busy Slots');
  assert.equal(usage.bars[0]?.start, FIRST);
  // The window's start, every six hours after it, then now.
  assert.deepEqual(usage.axis, ['00:00', '06:00', '12:00', '18:00', 'now']);
});

test('the Last 24 hours reads its half hours on the clock in the page\'s zone', () => {
  const usage = usageOf(day([]), { busiest: 0, total: 0, mean: 0 }, 4, 'Asia/Kolkata');
  assert.equal(usage.bars[0]?.label, '05:30–06:00: 0.0 busy Slots');
  assert.equal(usage.summary, 'busiest half hour 05:30–06:00, 0.0 · average 0.0 Slots');
  assert.deepEqual(usage.axis, ['05:30', '11:30', '17:30', '23:30', 'now']);
});

// heights_scale_to_the_pool_size_else_the_busiest_bucket, heights_stay_inside_the_bar_when_the_pool_is_smaller_than_the_busiest_bucket
test('a bar fills as a share of the Pool, else of the busiest half hour, and never spills out', () => {
  const heights = (size: number | null, total: number): number[] | undefined =>
    usageOf(day([['a', 1], ['b', 2]]), { busiest: 0, total, mean: 0 }, size).bars[0]?.fills.map((fill) => fill.height);
  assert.deepEqual(heights(8, 3), [12.5, 25]);
  // No Pool size, or an empty one: the busiest half hour is the whole chart.
  assert.deepEqual(heights(null, 2), [50, 100]);
  assert.deepEqual(heights(0, 2), [50, 100]);
  // A Pool that shrank below the busiest half hour gives way to it.
  assert.deepEqual(heights(1, 2), [50, 100]);
  // Nothing busy anywhere: nothing to scale to.
  assert.deepEqual(usageOf(day([['a', 0]]), { busiest: 0, total: 0, mean: 0 }, null).bars[0]?.fills.map((fill) => fill.height), [0]);
  const fill = usageOf(day([['a', 1]]), { busiest: 0, total: 1, mean: 0 }, 4).bars[0]?.fills[0];
  assert.deepEqual(fill, { project: 'a', colour: paletteSlot('a'), height: 25 });
});

// buckets_ending_before_the_oldest_event_have_no_data
test('a half hour the Events database does not reach back over says no data, not nothing', () => {
  const usage = usageOf([null, null, ...Array.from({ length: 46 }, () => [] as Array<[string, number]>)], { busiest: 47, total: 0, mean: 0 });
  assert.deepEqual(usage.bars[0], { start: FIRST, label: '00:00–00:30: no data', noData: true, fills: [] });
  assert.equal(usage.bars[2]?.noData, false);
});

test('the Last 24 hours says when no usage is recorded yet, and why when the Events database is unavailable', () => {
  assert.equal(usageOf(Array.from({ length: 48 }, () => null), null).summary, 'no usage recorded yet');
  const live = liveOf({ usage: { unavailable: 'missing' } });
  assert.deepEqual(ledgerView(live, query, NOW, 'UTC').usage, {
    kind: 'unavailable',
    explanation: ['No Events database in this State root; Katabatic may not have run yet.'],
  });
  // The Last 24 hours still shows with no status file.
  const none = ledgerView(liveOf({ status: { unreadable: 'missing' }, pool: null, children: [], projects: [] }), query, NOW, 'UTC');
  assert.equal(none.usage.kind, 'usage');
});

test('a Running card offers an abort of its Child only when actions are on and it has a Child id', () => {
  const live = (actions: boolean, slots: object[]) => withSlots(2, slots, { actions });
  const offers = (actions: boolean, slots: object[]) => statusOf(live(actions, slots)).running.cards.map((card) => card.abortOffer);
  const id = (slot: number) => holder(slot).id;
  assert.deepEqual(offers(true, [busy(0), busy(1)]), [id(0), id(1)]);
  assert.deepEqual(offers(false, [busy(0), busy(1)]), [null, null]);
  assert.deepEqual(offers(true, [{ slot: 0, state: 'busy', holder: { ...holder(0), id: null } }]), [null]);
});

test('a running security Child shows the source it sweeps where an issue would be, never claiming', () => {
  const live = withSlots(1, [busy(0, 'demo', { source: 'dependabot' })], { children: [childOf(0, 'demo', 'security', null, { source: 'dependabot' })] });
  const status = statusOf(live);
  const card = status.running.cards[0];
  assert.deepEqual(card?.issue, { text: 'dependabot', href: null });
  assert.equal(card?.kind, 'security');
  assert.equal(status.slots.items[0]?.kind === 'busy' ? status.slots.items[0].work : null, 'dependabot · security');
  // Before it claims, with no source either, it is still claiming.
  assert.equal(statusOf(withSlots(1, [busy(0)], { children: [childOf(0, 'demo', 'security', null)] })).running.cards[0]?.issue.text, 'claiming');
});
