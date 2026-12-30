// What sits above every page: the nav, the status age, the Look menu and the theme control.

import type { ComponentChild } from 'preact';
import type { AgeLine, PageHeader, Theme, ThemeControl } from '../meaning/chrome.ts';

/** `items` with a space between each, as the links of a nav read apart. */
export const spaced = (items: ComponentChild[]): ComponentChild[] =>
  items.flatMap((item, at) => (at === 0 ? [item] : [' ', item]));

// Line drawings in the text colour, with no `<title>`, which would add words to a link's text.
function ThemeIcon({ theme }: { theme: Theme }) {
  switch (theme) {
    case 'light':
      return (
        <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true">
          <circle cx="8" cy="8" r="3" />
          <path d="M8 1.5v1.5M8 13v1.5M1.5 8H3M13 8h1.5M3.4 3.4l1.1 1.1M11.5 11.5l1.1 1.1M3.4 12.6l1.1-1.1M11.5 4.5l1.1-1.1" />
        </svg>
      );
    case 'dark':
      return (
        <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round" aria-hidden="true">
          <path d="M13.5 9.5A5.5 5.5 0 1 1 6.5 2.5a4.5 4.5 0 0 0 7 7z" />
        </svg>
      );
    case 'auto':
      return (
        <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true">
          <circle cx="8" cy="8" r="5.5" />
          <path d="M8 2.5a5.5 5.5 0 0 1 0 11z" fill="currentColor" />
        </svg>
      );
  }
}

function ThemeSwitch({ control }: { control: ThemeControl }) {
  return (
    <p data-part="theme">
      {control.kind === 'switch' ? (
        <a href={control.href} title={control.name} aria-label={control.name}>
          <ThemeIcon theme={control.theme} />
        </a>
      ) : (
        <span role="img" aria-label={control.name} title={control.title}>
          <ThemeIcon theme={control.side} />
        </span>
      )}
    </p>
  );
}

function Age({ age }: { age: AgeLine }) {
  const { moment } = age;
  // The moment's own words end the line, so the exact time rides on just those.
  const before = moment === null ? age.text : age.text.slice(0, age.text.length - moment.text.length);
  return (
    <p data-part="status-age">
      {before}
      {moment !== null && (
        <time datetime={moment.iso} title={moment.exact}>
          {moment.text}
        </time>
      )}
    </p>
  );
}

export function Header({ header }: { header: PageHeader }) {
  const { nav, age, look, theme } = header;
  return (
    <header>
      <nav>
        {spaced(
          nav.map((link) => (
            <a href={link.href} aria-current={link.current ? 'page' : undefined}>
              {link.text}
            </a>
          )),
        )}
      </nav>
      <div>
        {age !== null && <Age age={age} />}
        <details aria-label="Look" data-part="look">
          <summary>{look.summary}</summary>
          <ul>
            {look.entries.map((entry) => (
              <li>
                <a href={entry.href} aria-current={entry.current ? 'true' : undefined}>
                  {entry.name}
                </a>
              </li>
            ))}
          </ul>
        </details>
        <ThemeSwitch control={theme} />
      </div>
    </header>
  );
}
