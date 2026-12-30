// The reader's Look and theme as the browser resolves them: the query's Look for one visit, else
// what the reader chose before, else the configured default. Pure, so the page's script and the
// Preact app share it.

export const LOOK_VALUES = [
  'ledger',
  'solarized',
  'catppuccin-frappe',
  'catppuccin-macchiato',
  'catppuccin-mocha',
  'gruvbox',
  'tokyo-night',
  'tokyo-night-storm',
  'tokyo-night-moon',
  'dracula',
  'nord',
  'nord-snow-storm',
] as const;

export type Theme = 'auto' | 'light' | 'dark';

export const LOOK_KEY = 'katabatic.look';
export const THEME_KEY = 'katabatic.theme';

/** The Looks that paint one side only, so a theme choice means nothing to them. */
export const ONE_SIDED: Record<string, 'light' | 'dark'> = { nord: 'dark', 'nord-snow-storm': 'light' };

export type Stored = { look: string | null; theme: string | null };

const isLook = (value: string | null | undefined): value is string =>
  value != null && (LOOK_VALUES as readonly string[]).includes(value);

/** The query's theme is deliberately not an input: a theme is only ever the reader's stored choice. */
export function appearance(
  asked: string | null,
  stored: Stored,
  defaultLook: string | undefined,
): { look: string; theme: Theme } {
  const look = [asked, stored.look, defaultLook].find(isLook) ?? 'ledger';
  const theme = stored.theme === 'light' || stored.theme === 'dark' ? stored.theme : 'auto';
  return { look, theme };
}

export type RootAttributes = {
  /** `data-look`; absent for the Ledger, which is the page without one. */
  look: string | null;
  /** `data-theme`; absent when there is nothing to pin. */
  theme: 'light' | 'dark' | null;
  /** The `color-scheme` the page declares. */
  scheme: 'light' | 'dark' | 'light dark';
};

export function rootAttributes({ look, theme }: { look: string; theme: Theme }): RootAttributes {
  const attribute = look === 'ledger' ? null : look;
  const side = ONE_SIDED[look];
  if (side !== undefined) return { look: attribute, theme: null, scheme: side };
  if (theme === 'auto') return { look: attribute, theme: null, scheme: 'light dark' };
  return { look: attribute, theme, scheme: theme };
}
