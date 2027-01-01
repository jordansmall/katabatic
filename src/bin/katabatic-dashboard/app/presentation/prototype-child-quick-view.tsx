// PROTOTYPE — throwaway, never merge. Lives only on branch worktree-prototype-child-quick-view.
// Question: how should the Ledger give a quick view of what a Child's page adds (Slot, Note, Why, exact times,
// CI, PR, Box image builds), and where does the link to the full page go?
// Three variants on the real Ledger (`/`), picked by `?variant=A|B|C`; every variant also links each
// Running card and History row to `/child/<id>`.
//   A  Inline: the facts lead the section that already opens under the card or row, above the log tabs.
//   B  Drawer: opening a Child slides a drawer in from the right with facts, image builds and logs; the list stays put.
//   C  Hover card: hovering or focusing a card or row shows its facts in a popover; logs open inline as today.
// No production gating exists in this build, so the switcher is always drawn: the branch is the gate.

import { useEffect, useRef, useState } from 'preact/hooks';
import { loadChild } from '../data/child.ts';
import { childView, type ChildFact, type ChildLogs, type ChildView } from '../meaning/child.ts';
import { parseQuery, rawQuery } from '../meaning/query.ts';
import type { LedgerPage } from '../view.ts';
import { ImageBuildsPanel, LogsPanel } from './child.tsx';

export type Variant = 'A' | 'B' | 'C';
const VARIANTS: { key: Variant; name: string }[] = [
  { key: 'A', name: 'Inline facts' },
  { key: 'B', name: 'Side drawer' },
  { key: 'C', name: 'Hover card' },
];

export const variant = (): Variant => {
  const asked = parseQuery(location.search).get('variant');
  return VARIANTS.some((v) => v.key === asked) ? (asked as Variant) : 'A';
};

/** The row or card already says these, so the quick views leave them out. */
const SAID = new Set(['Project', 'Kind', 'Issue']);

const childPageHref = (id: string): string => `/child/${id}${parseQuery(location.search).settings()}`;

/** The link to the full Child page, beside a card's timer or at the end of a History row. */
export const ChildPageLink = ({ id }: { id: string | null }) =>
  id === null ? (
    <span></span>
  ) : (
    <a class="proto-page-link" href={childPageHref(id)} aria-label="Child page" title="Open this Child's page">
      <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true">
        <rect x="2.5" y="2.5" width="11" height="11" rx="2" />
        <path d="M5 6h6M5 8.5h6M5 11h3.5" />
      </svg>
    </a>
  );

function FactValue({ fact }: { fact: ChildFact }) {
  if (fact.kind === 'time' && fact.moment !== null)
    return (
      <dd>
        <time datetime={fact.moment.iso} title={fact.moment.exact}>
          {fact.text}
        </time>
      </dd>
    );
  if (fact.kind === 'outcome') return <dd data-tone={fact.tone ?? undefined}>{fact.text}</dd>;
  return <dd class={fact.text === 'none' || fact.text === 'unknown' ? 'proto-none' : undefined}>{fact.text}</dd>;
}

/** The facts the row does not already say, as a dense grid of label over value. */
function Facts({ view, all = false }: { view: ChildView; all?: boolean }) {
  return (
    <dl class="proto-facts">
      {view.facts
        .filter((fact) => all || !SAID.has(fact.label))
        .map((fact) => (
          <div key={fact.label}>
            <dt>{fact.label}</dt>
            <FactValue fact={fact} />
          </div>
        ))}
    </dl>
  );
}

// ---- A: inline, leading the open shade ----

/** A History row already says these, besides the Project, Kind and Issue. */
const ROW_SAYS = new Set([...SAID, 'Duration', 'Pull request']);
const empty = (fact: ChildFact): boolean => fact.text === 'none' || fact.text === 'unknown';

/**
 * What A puts at the top of the open section, above the log tabs. A running card's line already says all a running
 * Child has (Outcome, Note, Why, Ended and PR only come with its end), so it gets the link alone.
 */
export function InlineLead({ view, id, running = false }: { view: ChildView | null; id: string | null; running?: boolean }) {
  if (view === null) return null;
  const facts = running ? [] : view.facts.filter((fact) => !ROW_SAYS.has(fact.label) && !empty(fact));
  const link =
    id === null ? null : (
      <a href={childPageHref(id)} class="proto-full">
        Child page →
      </a>
    );
  if (running) return <div class="proto-inline proto-inline-bare">{link}</div>;
  return (
    <div class="proto-inline">
      <div class="proto-inline-head">
        <span>{view.title}</span>
        {link}
      </div>
      <dl class="proto-facts">
        {facts.map((fact) => (
          <div key={fact.label}>
            <dt>{fact.label}</dt>
            <FactValue fact={fact} />
          </div>
        ))}
      </dl>
      {view.imageBuilds !== null && <ImageBuildsPanel page={{ kind: 'view', view }} />}
    </div>
  );
}

// ---- B: the drawer ----

export function Drawer({ page }: { page: LedgerPage | null }) {
  const close = useRef<HTMLAnchorElement>(null);
  const open = variant() === 'B' && page?.openId != null;
  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !(document.querySelector('dialog[open]') !== null)) close.current?.click();
    };
    addEventListener('keydown', onKey);
    return () => removeEventListener('keydown', onKey);
  }, [open]);
  if (!open || page === null) return null;
  const view = page.openView;
  const logs: ChildLogs | null = page.open === null ? null : { ...page.open, close: null };
  const closeHref = page.open?.close?.href ?? `/${parseQuery(location.search).without('open').with('tab', null)}`;
  return (
    <aside class="proto-drawer" aria-label={view?.title ?? 'Child'} data-colour={view?.colour}>
      <div class="proto-drawer-head">
        <h2>{view?.title ?? 'Loading the Child…'}</h2>
        {page.openId !== null && (
          <a href={childPageHref(page.openId)} class="proto-full">
            Child page →
          </a>
        )}
        <a ref={close} href={closeHref} class="proto-close" aria-label="Close" title="Close (Esc)">
          ✕
        </a>
      </div>
      {view !== null && (
        <>
          <Facts view={view} all />
          {view.imageBuilds !== null && <ImageBuildsPanel page={{ kind: 'view', view }} />}
        </>
      )}
      {logs !== null && <LogsPanel logs={logs} />}
    </aside>
  );
}

// ---- C: the hover card ----

const fetched = new Map<string, Promise<ChildView | null>>();
const viewOf = (id: string): Promise<ChildView | null> => {
  let asked = fetched.get(id);
  if (asked === undefined) {
    asked = loadChild(id).then((answer) => (answer.kind === 'page' ? childView(answer.child, parseQuery(location.search), Date.now() / 1000) : null));
    fetched.set(id, asked);
    // A running Child's facts move on; a later hover asks again.
    setTimeout(() => fetched.delete(id), 15_000);
  }
  return asked;
};

/** Handlers to spread on the card or row, and the card to draw inside it; inert outside variant C. */
export function useHoverCard(id: string | null) {
  const [shown, setShown] = useState(false);
  const [view, setView] = useState<ChildView | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  if (variant() !== 'C' || id === null) return { handlers: {}, card: null };
  const clear = () => timer.current !== null && clearTimeout(timer.current);
  const show = () => {
    clear();
    timer.current = setTimeout(() => {
      setShown(true);
      void viewOf(id).then(setView);
    }, 350);
  };
  const hide = () => {
    clear();
    timer.current = setTimeout(() => setShown(false), 150);
  };
  return {
    handlers: { onMouseEnter: show, onMouseLeave: hide, onFocusIn: show, onFocusOut: hide },
    card: shown ? (
      <aside class="proto-hover">
        {view === null ? (
          <p class="proto-none">Loading…</p>
        ) : (
          <>
            <div class="proto-inline-head">
              <span>{view.title}</span>
              <a href={childPageHref(id)} class="proto-full">
                Child page →
              </a>
            </div>
            <Facts view={view} />
            {view.imageBuilds !== null && <p class="proto-none">{view.imageBuilds.rows.length} Box image event(s) on its page</p>}
          </>
        )}
      </aside>
    ) : null,
  };
}

// ---- the switcher ----

function go(key: Variant): void {
  const url = new URL(location.href);
  url.search = rawQuery(location.search).with('variant', key);
  // A full load: every variant starts from the same first frame, and the address stays shareable.
  location.replace(url.toString());
}

export function PrototypeSwitcher() {
  const current = variant();
  const at = VARIANTS.findIndex((v) => v.key === current);
  const step = (by: number) => go(VARIANTS[(at + by + VARIANTS.length) % VARIANTS.length]!.key);
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      const target = event.target as HTMLElement | null;
      if (target?.closest('input, textarea, select, [contenteditable], [data-readable], [data-log]')) return;
      if (event.key === 'ArrowLeft') step(-1);
      if (event.key === 'ArrowRight') step(1);
    };
    addEventListener('keydown', onKey);
    return () => removeEventListener('keydown', onKey);
  });
  return (
    <div class="proto-switcher" role="group" aria-label="Prototype variant">
      <button type="button" onClick={() => step(-1)} aria-label="Previous variant">
        ‹
      </button>
      <span>
        {current} <small>({VARIANTS[at]!.name})</small>
      </span>
      <button type="button" onClick={() => step(1)} aria-label="Next variant">
        ›
      </button>
    </div>
  );
}
