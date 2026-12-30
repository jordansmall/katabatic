import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  eventsLoading,
  eventsRefused,
  eventsUnavailable,
  lookMenu,
  navLinks,
  noSuchPage,
  ownPath,
  notCurrent,
  pageHeader,
  statusAge,
  themeControl,
  updated,
} from './chrome.ts';
import { parseQuery } from './query.ts';

test('the nav carries the look and theme in force to the page not yet moved, and only the settings of the query', () => {
  const query = parseQuery('?look=nord&theme=dark&tz=60&project=a&before=x&live=off');
  assert.deepEqual(navLinks(query, 'events', { look: 'gruvbox', theme: 'dark' }, 'ledger'), [
    { text: 'Katabatic', href: '/?look=gruvbox&theme=dark&live=off', current: false },
    // The moved pages read their look and theme from storage, so their links carry neither.
    { text: 'Projects', href: '/projects?live=off', current: false },
    { text: 'Events', href: '/events?live=off', current: true },
  ]);
  const plain = { look: 'ledger', theme: 'auto' } as const;
  assert.deepEqual(navLinks(parseQuery(''), 'events', plain, 'ledger').map((link) => link.href), ['/', '/projects', '/events']);
  assert.deepEqual(navLinks(parseQuery(''), null, plain, 'ledger').map((link) => link.current), [false, false, false]);
});

test('the nav leaves out the default look and the auto theme, as a page without them shows them', () => {
  const hrefs = (look: string, theme: 'auto' | 'light', defaultLook: string) =>
    navLinks(parseQuery('?live=off'), 'events', { look, theme }, defaultLook).map((link) => link.href.split('?')[1]);
  assert.deepEqual(hrefs('dracula', 'auto', 'dracula'), ['live=off', 'live=off', 'live=off']);
  assert.deepEqual(hrefs('ledger', 'light', 'dracula'), ['look=ledger&theme=light&live=off', 'live=off', 'live=off']);
  assert.deepEqual(hrefs('ledger', 'auto', 'ledger'), ['live=off', 'live=off', 'live=off']);
});

test('the look menu lists every look with its value, the default one linked without look and the others with it', () => {
  const menu = lookMenu('/events', parseQuery('?theme=dark&look=nord&project=a'), 'nord', 'dracula');
  assert.equal(menu.summary, 'Look: Nord');
  assert.deepEqual(
    menu.entries.map((entry) => entry.name),
    ['Ledger', 'Solarized', 'Catppuccin Frappé', 'Catppuccin Macchiato', 'Catppuccin Mocha', 'Gruvbox',
      'Tokyo Night', 'Tokyo Night Storm', 'Tokyo Night Moon', 'Dracula', 'Nord', 'Nord Snow Storm'],
  );
  const entry = (name: string) => menu.entries.find((candidate) => candidate.name === name);
  assert.equal(entry('Dracula')?.href, '/events?theme=dark&project=a');
  assert.equal(entry('Ledger')?.href, '/events?theme=dark&project=a&look=ledger');
  assert.equal(entry('Nord Snow Storm')?.href, '/events?theme=dark&project=a&look=nord-snow-storm');
  assert.equal(entry('Catppuccin Frappé')?.href, '/events?theme=dark&project=a&look=catppuccin-frappe');
  assert.equal(entry('Catppuccin Frappé')?.value, 'catppuccin-frappe');
  assert.equal(entry('Ledger')?.value, 'ledger');
  assert.deepEqual(menu.entries.filter((candidate) => candidate.current).map((candidate) => candidate.name), ['Nord']);
});

test('the Ledger is a look like any other when another is the default', () => {
  const ledger = lookMenu('/events', parseQuery(''), 'ledger', 'ledger');
  assert.equal(ledger.summary, 'Look: Ledger');
  assert.equal(ledger.entries[0]?.href, '/events');
  const chosen = lookMenu('/events', parseQuery(''), 'ledger', 'dracula');
  assert.deepEqual(chosen.entries[0], { name: 'Ledger', value: 'ledger', href: '/events?look=ledger', current: true });
  assert.equal(chosen.entries.find((entry) => entry.name === 'Dracula')?.href, '/events');
});

test('the theme switch names the setting and the next step it takes', () => {
  const cases: ['auto' | 'light' | 'dark', string, string][] = [
    ['auto', 'Theme: Auto. Switch to Light', 'light'],
    ['light', 'Theme: Light. Switch to Dark', 'dark'],
    ['dark', 'Theme: Dark. Switch to Auto', 'auto'],
  ];
  for (const [theme, name, next] of cases) {
    assert.deepEqual(themeControl({ look: 'gruvbox', theme }), { kind: 'switch', theme, name, next }, theme);
  }
});

test('a look with one side only shows that side as a note, not a switch', () => {
  assert.deepEqual(themeControl({ look: 'nord', theme: 'light' }), {
    kind: 'one-side',
    side: 'dark',
    name: 'Theme: Dark only',
    title: 'Dark only',
  });
  assert.deepEqual(themeControl({ look: 'nord-snow-storm', theme: 'auto' }), {
    kind: 'one-side',
    side: 'light',
    name: 'Theme: Light only',
    title: 'Light only',
  });
});

test('the age line words the age the server worked out, with the exact time behind it', () => {
  const written = Date.parse('2026-01-02T12:00:00Z') / 1000;
  const exact = { exact: '2026-01-02 12:00:00 UTC', iso: '2026-01-02T12:00:00Z' };
  const expected = { text: 'Status written 3 minutes ago', moment: { text: '3 minutes ago', ...exact } };
  // A browser clock ten minutes off either way changes nothing.
  assert.deepEqual(statusAge({ written, age: 180 }, written + 180, 'UTC'), expected);
  assert.deepEqual(statusAge({ written, age: 180 }, written + 180 + 600, 'UTC'), expected);
  assert.deepEqual(statusAge({ written, age: 180 }, written + 180 - 600, 'UTC'), expected);
  assert.equal(statusAge({ written, age: null }, written + 60, 'UTC')?.text, 'Status written 1 minute ago');
  assert.deepEqual(statusAge({ written: null, age: null }, written, 'UTC'), {
    text: 'Status written at an unknown time',
    moment: null,
  });
  assert.equal(statusAge({ unreadable: 'missing' }, written, 'UTC'), null);
});

test('an Events database that cannot be read is explained by its case', () => {
  assert.deepEqual(eventsUnavailable('missing'), ['No Events database in this State root; Katabatic may not have run yet.']);
  assert.deepEqual(eventsUnavailable('unopenable'), ['The Events database cannot be opened.']);
  assert.deepEqual(eventsUnavailable('unreadable'), ['The Events database cannot be read.']);
  assert.deepEqual(eventsUnavailable('no-views'), [
    'The Events database lacks the ',
    { code: 'events_v1' },
    ' and ',
    { code: 'children_v1' },
    ' views this Dashboard reads.',
  ]);
});

test('the header is the nav, the age line when there is a status, the Look menu and the theme control', () => {
  const query = parseQuery('?tz=60');
  const inForce = { look: 'gruvbox', theme: 'auto' } as const;
  const written = Date.parse('2026-01-02T12:00:00Z') / 1000;
  const header = pageHeader('/events', query, { written, age: 0 }, written + 5, 'UTC', 'events', inForce, 'ledger');
  assert.deepEqual(header.nav.map((link) => [link.text, link.href, link.current]), [
    ['Katabatic', '/?look=gruvbox', false],
    ['Projects', '/projects', false],
    ['Events', '/events', true],
  ]);
  assert.equal(header.age?.text, 'Status written just now');
  assert.equal(header.look.summary, 'Look: Gruvbox');
  assert.equal(header.theme.kind, 'switch');
  // Without a readable status the header has no age.
  const without = (status: Parameters<typeof pageHeader>[2]) =>
    pageHeader('/events', query, status, written, 'UTC', 'events', inForce, 'ledger').age;
  assert.equal(without({ unreadable: 'missing' }), null);
  assert.equal(without(null), null);
});

test('the Events page reads no theme from its query, so its Look menu links do not carry one', () => {
  const inForce = { look: 'nord', theme: 'dark' } as const;
  const hrefs = (current: 'events' | 'ledger') =>
    pageHeader('/events', parseQuery('?theme=dark&live=off'), null, 0, undefined, current, inForce, 'ledger').look.entries.map((entry) => entry.href);
  assert.equal(hrefs('events')[1], '/events?live=off&look=solarized');
  assert.equal(hrefs('ledger')[1], '/events?theme=dark&live=off&look=solarized');
});

test('the Projects page reads no theme from its query either', () => {
  const inForce = { look: 'nord', theme: 'dark' } as const;
  const header = pageHeader('/projects', parseQuery('?theme=dark&live=off'), null, 0, undefined, 'projects', inForce, 'ledger');
  assert.equal(header.look.entries[1]?.href, '/projects?live=off&look=solarized');
});


test('once the Ledger is the app, its link carries no look or theme either, as it reads them from storage', () => {
  const query = parseQuery('?look=nord&theme=dark&live=off');
  const inForce = { look: 'gruvbox', theme: 'dark' } as const;
  assert.deepEqual(navLinks(query, 'ledger', inForce, 'ledger', true).map((link) => link.href), ['/?live=off', '/projects?live=off', '/events?live=off']);
  assert.equal(navLinks(query, 'ledger', inForce, 'ledger', true)[0]?.current, true);
  // Without it, the server's Ledger still takes them from the link.
  assert.equal(navLinks(query, 'ledger', inForce, 'ledger', false)[0]?.href, '/?look=gruvbox&theme=dark&live=off');
  const header = (moved: boolean) => pageHeader('/', parseQuery('?theme=dark&live=off'), null, 0, undefined, 'ledger', inForce, 'ledger', moved);
  assert.equal(header(true).look.entries[1]?.href, '/?live=off&look=solarized');
  assert.equal(header(false).look.entries[1]?.href, '/?theme=dark&live=off&look=solarized');
  assert.equal(header(true).nav[0]?.href, '/?live=off');
});
test('a feed that is loading, unreadable or not answered says so in a plain sentence', () => {
  assert.equal(eventsLoading, 'Loading events.');
  assert.equal(
    eventsRefused('unreadable'),
    'The events are not shown: the Dashboard answered in a form this page does not understand.',
  );
  assert.equal(eventsRefused('failed'), 'The events are not shown: the Dashboard did not answer.');
});

test('a page that cannot reach the server says what it shows is the last it knew', () => {
  assert.equal(notCurrent, 'Not current: the Dashboard cannot be reached, so this is what was last known.');
});

test('a page on an old build, or answered in a form it cannot read, says it shows what was last known until reloaded', () => {
  assert.equal(
    updated,
    'Updated: the Dashboard has changed, or answered in a form this page cannot read, so this page shows what was last known until it is reloaded.',
  );
});

test('an address with no page is named in the words the server used for it', () => {
  assert.deepEqual(noSuchPage('/evnets'), { heading: 'Not found', sentence: 'No such page: /evnets' });
});

test('a link to the page at an address never starts with two slashes, which would leave this host', () => {
  assert.equal(ownPath('//evil.example'), '/evil.example');
  assert.equal(ownPath('/\\evil.example'), '/evil.example');
  assert.equal(ownPath('/no/such/page'), '/no/such/page');
});
