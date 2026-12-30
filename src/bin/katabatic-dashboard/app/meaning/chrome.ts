// What sits around a page on every page: the nav, the Look menu, the theme control, the status
// file's age line, and the words for an Events database that cannot be read.

import { LOOK_VALUES, ONE_SIDED, type Theme } from './appearance.ts';
import type { StatusFile, UnavailableCase } from './live.ts';
import type { PageQuery } from './query.ts';
import { agoMoment, type Moment } from './times.ts';

export type NavLink = { text: string; href: string; current: boolean };
export type NavEntry = 'ledger' | 'projects' | 'events';

/** What the reader sees in force: the Look and theme the page is drawn in. */
export type InForce = { look: string; theme: Theme };

/**
 * The links carry only the settings, never another page's own parameters. A page not yet moved
 * still reads its Look and theme from its query, so its link carries the ones in force, minus what
 * it would show anyway; the Events and Projects pages read them from storage, so their links carry neither,
 * and nor does the Ledger's once `ledgerMoved`.
 */
export function navLinks(query: PageQuery, current: NavEntry | null, inForce: InForce, defaultLook: string, ledgerMoved = false): NavLink[] {
  const live = query.without('look').without('theme').settings().slice(1);
  const joined = (...segments: string[]): string => {
    const all = [...segments, ...(live === '' ? [] : [live])].join('&');
    return all === '' ? '' : `?${all}`;
  };
  const carried = joined(
    ...(inForce.look === defaultLook ? [] : [`look=${inForce.look}`]),
    ...(inForce.theme === 'auto' ? [] : [`theme=${inForce.theme}`]),
  );
  const pages: [NavEntry, string, string, string][] = [
    ['ledger', '/', 'Katabatic', ledgerMoved ? joined() : carried],
    ['projects', '/projects', 'Projects', joined()],
    ['events', '/events', 'Events', joined()],
  ];
  return pages.map(([entry, path, text, settings]) => ({ text, href: `${path}${settings}`, current: entry === current }));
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

export type LookMenu = { summary: string; entries: { name: string; value: string; href: string; current: boolean }[] };

/**
 * Every look, with the `value` a choice remembers and a shareable link to `path` with the page's
 * own query; the default look's link has no `look`.
 */
export function lookMenu(path: string, query: PageQuery, current: string, defaultLook: string): LookMenu {
  return {
    summary: `Look: ${LOOKS.find(([value]) => value === current)?.[1]}`,
    entries: LOOKS.map(([value, name]) => ({
      name,
      value,
      href: `${path}${query.with('look', value === defaultLook ? null : value)}`,
      current: value === current,
    })),
  };
}

export type { Theme };
const THEMES: Theme[] = ['auto', 'light', 'dark'];
const THEME_NAMES: Record<Theme, string> = { auto: 'Auto', light: 'Light', dark: 'Dark' };

export type ThemeControl =
  // `next` is the step a choice takes; Auto is no pin at all.
  | { kind: 'switch'; theme: Theme; name: string; next: Theme }
  // A one-sided look ignores the pin, so it has a fixed icon and nothing to choose.
  | { kind: 'one-side'; side: 'light' | 'dark'; name: string; title: string };

export function themeControl({ look, theme }: InForce): ThemeControl {
  const side = ONE_SIDED[look];
  if (side !== undefined) {
    const title = `${THEME_NAMES[side]} only`;
    return { kind: 'one-side', side, name: `Theme: ${title}`, title };
  }
  const next = THEMES[(THEMES.indexOf(theme) + 1) % THEMES.length] as Theme;
  return { kind: 'switch', theme, name: `Theme: ${THEME_NAMES[theme]}. Switch to ${THEME_NAMES[next]}`, next };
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
  inForce: InForce,
  defaultLook: string,
  ledgerMoved = false,
): PageHeader {
  return {
    nav: navLinks(query, current, inForce, defaultLook, ledgerMoved),
    age: status === null ? null : statusAge(status, now, zone),
    // The Events, Projects, Child and (moved) Ledger pages read their theme from storage, so a `theme` in a link would be dead.
    look: lookMenu(path, current === 'events' || current === 'projects' || path.startsWith('/child/') || (current === 'ledger' && ledgerMoved) ? query.without('theme') : query, inForce.look, defaultLook),
    theme: themeControl(inForce),
  };
}

export const eventsLoading = 'Loading events.';

export const projectsLoading = 'Loading projects.';

/** Said in place of the cards on a page the server has left behind: it will never be given the Live view. */
export const projectsNotShown = 'The projects are not shown: the Dashboard answered in a form this page does not understand.';

/** A feed that cannot be drawn: `unreadable` is an answer of another shape, `failed` no answer. */
export const eventsRefused = (why: 'unreadable' | 'failed'): string =>
  `The events are not shown: the Dashboard ${
    why === 'unreadable' ? 'answered in a form this page does not understand' : 'did not answer'
  }.`;

/** Said beside the status age while the page cannot reach the server and shows what it last knew. */
export const notCurrent = 'Not current: the Dashboard cannot be reached, so this is what was last known.';

/** Said in place of `notCurrent` once a newer build is serving, or the server answers in a form this build cannot read. */
export const updated =
  'Updated: the Dashboard has changed, or answered in a form this page cannot read, so this page shows what was last known until it is reloaded.';

/** Said, in place of a page, for an address the Dashboard has no page for. */
export const noSuchPage = (path: string): { heading: string; sentence: string } => ({
  heading: 'Not found',
  sentence: `No such page: ${path}`,
});

/** `path` as a link may carry it: a leading `//` or `/\` would make the link another host's. */
export const ownPath = (path: string): string => `/${path.replace(/^[/\\]+/, '')}`;

export const childLoading = 'Loading the Child.';

/** A Child that cannot be drawn: `unreadable` is an answer of another shape, `failed` no answer. */
export const childRefused = (why: 'unreadable' | 'failed'): string =>
  `The Child is not shown: the Dashboard ${why === 'unreadable' ? 'answered in a form this page does not understand' : 'did not answer'}.`;

export const ledgerLoading = 'Loading the Ledger.';

/** Said in place of the Ledger on a page the server has left behind: it will never be given the Live view. */
export const ledgerNotShown = 'The Ledger is not shown: the Dashboard answered in a form this page does not understand.';

export const historyLoading = 'Loading History.';

/** A History that cannot be drawn: `unreadable` is an answer of another shape, `failed` no answer. */
export const historyRefused = (why: 'unreadable' | 'failed'): string =>
  `History is not shown: the Dashboard ${why === 'unreadable' ? 'answered in a form this page does not understand' : 'did not answer'}.`;
