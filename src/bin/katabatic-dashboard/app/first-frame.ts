// Runs as a blocking classic script in the app page's head, so the reader's Look and theme are on
// `<html>` before the first frame. It only reads storage: choosing is the app's job.

import { appearance, LOOK_KEY, rootAttributes, THEME_KEY } from './meaning/appearance.ts';

const root = document.documentElement;

// Storage throws when the browser has it disabled; that is the same as nothing remembered.
const remembered = (key: string): string | null => {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
};

const asked = /(?:^|[?&])look=([^&]*)/.exec(location.search)?.[1] ?? null;
const { look, theme, scheme } = rootAttributes(
  appearance(
    asked,
    { look: remembered(LOOK_KEY), theme: remembered(THEME_KEY) },
    root.dataset.defaultLook,
  ),
);

if (look === null) root.removeAttribute('data-look');
else root.dataset.look = look;
if (theme === null) root.removeAttribute('data-theme');
else root.dataset.theme = theme;
document.querySelector('meta[name="color-scheme"]')?.setAttribute('content', scheme);
