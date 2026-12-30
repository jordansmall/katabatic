// What sits around a page on every page: the nav, the Look menu, the theme control, the status
// file's age line, and the words for an Events database that cannot be read.

import { LOOK_VALUES, ONE_SIDED, type Theme } from './appearance.ts';
import type { StatusFile, UnavailableCase } from './live.ts';
import type { PageQuery } from './query.ts';
import { agoMoment, type Moment } from './times.ts';

export type NavLink = { text: string; href: string; current: boolean };
export type NavEntry = 'ledger' | 'projects' | 'events';

/** The links carry only the settings, never another page's own parameters. */
export function navLinks(query: PageQuery, current: NavEntry | null): NavLink[] {
  const settings = query.settings();
  const pages: [NavEntry, string, string][] = [
    ['ledger', '/', 'Katabatic'],
    ['projects', '/projects', 'Projects'],
    ['events', '/events', 'Events'],
  ];
  return pages.map(([entry, path, text]) => ({ text, href: `${path}${settings}`, current: entry === current }));
}

// `value` is what the `look` parameter says; the Ledger's own is also the default of a page that
// names none, so it is the one a description can name.
const LOOK_NAMES: Record<(typeof LOOK_VALUES)[number], string> = {
  ledger: 'Ledger',
  solarized: 'Solarized',
  'catppuccin-frappe': 'Catppuccin Frappé',
  'catppuccin-macchiato': 'Catppuccin Macchiato',
  'catppuccin-mocha': 'Catppuccin Mocha',
  gruvbox: 'Gruvbox',
  'tokyo-night': 'Tokyo Night',
  'tokyo-night-storm': 'Tokyo Night Storm',
  'tokyo-night-moon': 'Tokyo Night Moon',
  dracula: 'Dracula',
  nord: 'Nord',
  'nord-snow-storm': 'Nord Snow Storm',
};
const LOOKS: [value: string, name: string][] = LOOK_VALUES.map((value) => [value, LOOK_NAMES[value]]);

/** The `look` value in force: the query's when it names a known look, else `defaultLook`. */
export function currentLook(query: PageQuery, defaultLook = 'ledger'): string {
  const asked = query.get('look');
  return LOOKS.some(([value]) => value === asked) ? (asked as string) : defaultLook;
}

export type LookMenu = { summary: string; entries: { name: string; href: string; current: boolean }[] };

/** Every look as a plain link to `path` with the page's own query; the default look's address has no `look`. */
export function lookMenu(path: string, query: PageQuery, defaultLook = 'ledger'): LookMenu {
  const current = currentLook(query, defaultLook);
  return {
    summary: `Look: ${LOOKS.find(([value]) => value === current)?.[1]}`,
    entries: LOOKS.map(([value, name]) => ({
      name,
      href: `${path}${query.with('look', value === defaultLook ? null : value)}`,
      current: value === current,
    })),
  };
}

export type { Theme };
const THEMES: Theme[] = ['auto', 'light', 'dark'];
const THEME_NAMES: Record<Theme, string> = { auto: 'Auto', light: 'Light', dark: 'Dark' };

export type ThemeControl =
  // `href` leads to the next step; Auto is the absence of a `theme`.
  | { kind: 'switch'; theme: Theme; name: string; href: string }
  // A one-sided look ignores the pin, so it has a fixed icon and no link.
  | { kind: 'one-side'; side: 'light' | 'dark'; name: string; title: string };

export function themeControl(path: string, query: PageQuery, defaultLook = 'ledger'): ThemeControl {
  const side = ONE_SIDED[currentLook(query, defaultLook)];
  if (side !== undefined) {
    const title = `${THEME_NAMES[side]} only`;
    return { kind: 'one-side', side, name: `Theme: ${title}`, title };
  }
  const asked = query.get('theme');
  const theme = THEMES.find((candidate) => candidate === asked) ?? 'auto';
  const next = THEMES[(THEMES.indexOf(theme) + 1) % THEMES.length] as Theme;
  return {
    kind: 'switch',
    theme,
    name: `Theme: ${THEME_NAMES[theme]}. Switch to ${THEME_NAMES[next]}`,
    href: `${path}${query.with('theme', next === 'auto' ? null : next)}`,
  };
}

export type AgeLine = { text: string; moment: Moment | null };

/**
 * The status file's age line; `null` when there is no status to date. The age is the server's, so a
 * browser clock that is off does not show; `now` serves only where the server gave no age.
 */
export function statusAge(status: StatusFile, now: number, zone?: string): AgeLine | null {
  if ('unreadable' in status) return null;
  if (status.written === null) return { text: 'Status written at an unknown time', moment: null };
  const moment = agoMoment(status.written, status.age === null ? now : status.written + status.age, zone);
  return { text: `Status written ${moment.text}`, moment };
}

/** Words with a part that is a name in code, as the Events database's views are. */
export type Explanation = (string | { code: string })[];

export function eventsUnavailable(why: UnavailableCase): Explanation {
  switch (why) {
    case 'missing':
      return ['No Events database in this State root; Katabatic may not have run yet.'];
    case 'unopenable':
      return ['The Events database cannot be opened.'];
    case 'unreadable':
      return ['The Events database cannot be read.'];
    case 'no-views':
      return [
        'The Events database lacks the ',
        { code: 'events_v1' },
        ' and ',
        { code: 'children_v1' },
        ' views this Dashboard reads.',
      ];
  }
}

export type PageHeader = { nav: NavLink[]; age: AgeLine | null; look: LookMenu; theme: ThemeControl };

/** What sits above a page; `status` is the Live view's, `null` while there is none yet. */
export function pageHeader(
  path: string,
  query: PageQuery,
  status: StatusFile | null,
  now: number,
  zone: string | undefined,
  current: NavEntry | null,
  defaultLook = 'ledger',
): PageHeader {
  return {
    nav: navLinks(query, current),
    age: status === null ? null : statusAge(status, now, zone),
    look: lookMenu(path, query, defaultLook),
    theme: themeControl(path, query, defaultLook),
  };
}

export const eventsLoading = 'Loading events.';

/** A feed that cannot be drawn: `unreadable` is an answer of another shape, `failed` no answer. */
export const eventsRefused = (why: 'unreadable' | 'failed'): string =>
  `The events are not shown: the Dashboard ${
    why === 'unreadable' ? 'answered in a form this page does not understand' : 'did not answer'
  }.`;
