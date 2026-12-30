import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  eventsLoading,
  eventsRefused,
  eventsUnavailable,
  lookMenu,
  navLinks,
  pageHeader,
  statusAge,
  themeControl,
} from './chrome.ts';
import { parseQuery } from './query.ts';

test('the nav links each page with only the settings, and marks the current one', () => {
  const query = parseQuery('?look=nord&theme=dark&tz=60&project=a&before=x&live=off');
  assert.deepEqual(navLinks(query, 'events'), [
    { text: 'Katabatic', href: '/?look=nord&theme=dark&live=off', current: false },
    { text: 'Projects', href: '/projects?look=nord&theme=dark&live=off', current: false },
    { text: 'Events', href: '/events?look=nord&theme=dark&live=off', current: true },
  ]);
  assert.deepEqual(navLinks(parseQuery(''), 'events').map((link) => link.href), ['/', '/projects', '/events']);
  assert.deepEqual(navLinks(parseQuery(''), null).map((link) => link.current), [false, false, false]);
});

test('the look menu lists every look, the default one without look and the others with it', () => {
  const menu = lookMenu('/events', parseQuery('?theme=dark&look=nord&project=a'), 'dracula');
  assert.equal(menu.summary, 'Look: Nord');
  assert.deepEqual(
    menu.entries.map((entry) => entry.name),
    ['Ledger', 'Solarized', 'Catppuccin Frappé', 'Catppuccin Macchiato', 'Catppuccin Mocha', 'Gruvbox',
      'Tokyo Night', 'Tokyo Night Storm', 'Tokyo Night Moon', 'Dracula', 'Nord', 'Nord Snow Storm'],
  );
  const href = (name: string) => menu.entries.find((entry) => entry.name === name)?.href;
  assert.equal(href('Dracula'), '/events?theme=dark&project=a');
  assert.equal(href('Ledger'), '/events?theme=dark&project=a&look=ledger');
  assert.equal(href('Nord Snow Storm'), '/events?theme=dark&project=a&look=nord-snow-storm');
  assert.equal(href('Catppuccin Frappé'), '/events?theme=dark&project=a&look=catppuccin-frappe');
  assert.deepEqual(menu.entries.filter((entry) => entry.current).map((entry) => entry.name), ['Nord']);
});

test('a look the query does not name, or names unknown, is the default look', () => {
  for (const search of ['', '?look=nosuch', '?look=']) {
    const menu = lookMenu('/events', parseQuery(search), 'dracula');
    assert.equal(menu.summary, 'Look: Dracula', search);
    assert.equal(menu.entries.find((entry) => entry.current)?.href, '/events', search);
  }
  const ledger = lookMenu('/events', parseQuery(''));
  assert.equal(ledger.summary, 'Look: Ledger');
  assert.equal(ledger.entries[0]?.href, '/events');
  // The Ledger is a look like any other when another is the default.
  const chosen = lookMenu('/events', parseQuery('?look=ledger'), 'dracula');
  assert.deepEqual(chosen.entries[0], { name: 'Ledger', href: '/events?look=ledger', current: true });
  assert.equal(chosen.entries.find((entry) => entry.name === 'Dracula')?.href, '/events');
});

test('the theme switch names the setting and the next step, and links to the next one', () => {
  const cases: [string, string, string, string | null][] = [
    ['', 'auto', 'Theme: Auto. Switch to Light', '/events?theme=light'],
    ['?theme=light&look=gruvbox', 'light', 'Theme: Light. Switch to Dark', '/events?look=gruvbox&theme=dark'],
    ['?theme=dark&project=a', 'dark', 'Theme: Dark. Switch to Auto', '/events?project=a'],
    ['?theme=sepia', 'auto', 'Theme: Auto. Switch to Light', '/events?theme=light'],
  ];
  for (const [search, theme, name, href] of cases) {
    assert.deepEqual(themeControl('/events', parseQuery(search)), { kind: 'switch', theme, name, href }, search);
  }
});

test('a look with one side only shows that side as a note, not a switch', () => {
  assert.deepEqual(themeControl('/events', parseQuery('?look=nord&theme=light')), {
    kind: 'one-side',
    side: 'dark',
    name: 'Theme: Dark only',
    title: 'Dark only',
  });
  assert.deepEqual(themeControl('/events', parseQuery('?look=nord-snow-storm')), {
    kind: 'one-side',
    side: 'light',
    name: 'Theme: Light only',
    title: 'Light only',
  });
  assert.equal(themeControl('/events', parseQuery(''), 'nord').kind, 'one-side');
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
  const query = parseQuery('?look=gruvbox&tz=60');
  const written = Date.parse('2026-01-02T12:00:00Z') / 1000;
  const header = pageHeader('/events', query, { written, age: 0 }, written + 5, 'UTC', 'events');
  assert.deepEqual(header.nav.map((link) => [link.text, link.href, link.current]), [
    ['Katabatic', '/?look=gruvbox', false],
    ['Projects', '/projects?look=gruvbox', false],
    ['Events', '/events?look=gruvbox', true],
  ]);
  assert.equal(header.age?.text, 'Status written just now');
  assert.equal(header.look.summary, 'Look: Gruvbox');
  assert.equal(header.theme.kind, 'switch');
  // Without a readable status the header has no age.
  assert.equal(pageHeader('/events', query, { unreadable: 'missing' }, written, 'UTC', 'events').age, null);
  assert.equal(pageHeader('/events', query, null, written, 'UTC', 'events').age, null);
});

test('a feed that is loading, unreadable or not answered says so in a plain sentence', () => {
  assert.equal(eventsLoading, 'Loading events.');
  assert.equal(
    eventsRefused('unreadable'),
    'The events are not shown: the Dashboard answered in a form this page does not understand.',
  );
  assert.equal(eventsRefused('failed'), 'The events are not shown: the Dashboard did not answer.');
});
