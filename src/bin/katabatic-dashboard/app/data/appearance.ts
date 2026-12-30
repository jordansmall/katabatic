// The reader's Look and theme where the browser keeps them, and where the page shows them. The
// first-frame script and the app both read storage and apply to the root element through these.

import { LOOK_KEY, THEME_KEY, type RootAttributes, type Stored, type Theme } from '../meaning/appearance.ts';

// Storage throws when the browser has it disabled; that is the same as nothing remembered, and a
// choice that cannot be kept still applies to the page.
const attempt = <T>(fn: () => T, otherwise: T): T => {
  try {
    return fn();
  } catch {
    return otherwise;
  }
};

export const remembered = (): Stored => ({
  look: attempt(() => localStorage.getItem(LOOK_KEY), null),
  theme: attempt(() => localStorage.getItem(THEME_KEY), null),
});

/** Keeps what was chosen; Auto is no pin, so it is the absence of a stored theme. */
export function remember(choice: { look?: string; theme?: Theme }): void {
  const { look, theme } = choice;
  if (look !== undefined) attempt(() => localStorage.setItem(LOOK_KEY, look), undefined);
  if (theme === 'auto') attempt(() => localStorage.removeItem(THEME_KEY), undefined);
  else if (theme !== undefined) attempt(() => localStorage.setItem(THEME_KEY, theme), undefined);
}

export function applyToRoot({ look, theme, scheme }: RootAttributes): void {
  const root = document.documentElement;
  if (look === null) root.removeAttribute('data-look');
  else root.dataset.look = look;
  if (theme === null) root.removeAttribute('data-theme');
  else root.dataset.theme = theme;
  document.querySelector('meta[name="color-scheme"]')?.setAttribute('content', scheme);
}
