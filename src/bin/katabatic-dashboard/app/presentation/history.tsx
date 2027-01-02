// The Ledger's History panel: the filters, the finished Children and the Projects' own events by day, or why there are none.

import { Fragment } from 'preact';
import { useLayoutEffect, useRef, useState } from 'preact/hooks';
import type { ChildRow, EmptyHistory, EventRow, HistoryDay, HistoryFilters } from '../meaning/history.ts';
import type { ChildLogs } from '../meaning/child.ts';
import type { Link } from '../meaning/sentences.ts';
import type { LedgerPage } from '../view.ts';
import { arrivals, arrive, type Held, hold, leave } from './arrival.ts';
import { LogsPanel } from './child.tsx';
import { words } from './events.tsx';
import { Explained } from './ledger.tsx';
import { ExternalLink } from './links.tsx';
import { spaced } from './header.tsx';
import { type HeadingItem, heldItems, type HistoryItem, regroup, type RowItem } from './history-held.ts';
import { LoadMarker } from './load-marker.tsx';

const Anchor = ({ link }: { link: Link }) => <a href={link.href}>{link.text}</a>;

function Filters({ filters }: { filters: HistoryFilters }) {
  const current = (link: HistoryFilters['failed']) => (
    <a key={link.href} href={link.href} aria-current={link.current ? 'true' : undefined}>
      {link.text}
    </a>
  );
  return (
    <p>
      {spaced([<Anchor link={filters.events} />, ...filters.projects.map(current), current(filters.failed)])}
    </p>
  );
}

function Work({ work }: { work: ChildRow['work'] }) {
  const { issue, kind, note, log } = work;
  const issueText = issue.href === null ? issue.text : <ExternalLink href={issue.href} text={issue.text} />;
  // The row's link is stretched over it, so an issue link cannot sit inside it: it sits beside the link, which then holds only the kind.
  if (log !== null && issue.href !== null) {
    return (
      <span data-work="">
        {issueText}{' '}
        <a data-open="" href={log.href} aria-label={log.text}>
          {kind}
        </a>
      </span>
    );
  }
  const text = (
    <>
      {issueText}
      {kind !== null && ` ${kind}`}
      {note !== null && ` · ${note}`}
    </>
  );
  return log === null ? <span>{text}</span> : <a data-open="" href={log.href} aria-label={log.text}>{text}</a>;
}

/** What a list's rows and headings draw with: whether the draw adds the item, or keeps it leaving, and the call that removes it once it has left. */
interface Motion {
  fresh: boolean;
  leaving: boolean;
  onGone: () => void;
}

// Only the draw that adds the item arrives it, and only the one that keeps it leaving starts the leave: both are read on mounting, and a later draw of the item is an update.
function useMotion<E extends HTMLElement>({ fresh, leaving, onGone }: Motion) {
  const item = useRef<E>(null);
  useLayoutEffect(() => {
    if (item.current === null) return;
    if (!leaving) {
      if (fresh) arrive(item.current);
      return;
    }
    let kept = true;
    void leave(item.current).then(() => kept && onGone());
    return () => {
      kept = false;
    };
  }, []);
  return item;
}

// A leaving item is inert and hidden from assistive technology, as a leaving Running card is.
const leavingProps = (leaving: boolean) => ({ inert: leaving, 'aria-hidden': leaving ? ('true' as const) : undefined });

function Heading({ day, motion }: { day: HeadingItem['day']; motion: Motion }) {
  const item = useMotion<HTMLHeadingElement>(motion);
  return (
    <h3 ref={item} data-key={day.key} {...leavingProps(motion.leaving)}>
      {day.heading}
    </h3>
  );
}

function Child({ row, logs, motion }: { row: ChildRow; logs: ChildLogs | null; motion: Motion }) {
  const { time, outcome, run, pr } = row;
  const open = row.work.log?.shown === true ? logs : null;
  const item = useMotion<HTMLLIElement>(motion);
  return (
    <li ref={item} class={open === null ? undefined : 'open'} data-key={row.id ?? undefined} data-tone={row.tone} data-colour={row.project.colour} {...leavingProps(motion.leaving)}>
      <div>
        {time.moment === null ? (
          <time title={time.started ?? undefined}>{time.text}</time>
        ) : (
          <time datetime={time.moment.iso} title={time.started ?? undefined}>
            {time.text}
          </time>
        )}{' '}
        <span>
          <span data-colour={row.project.colour}></span>
          {row.project.name}
        </span>{' '}
        <Work work={row.work} /> <span data-outcome="" data-settle={outcome.settle ?? undefined} title={outcome.title ?? undefined}>{outcome.text}</span>{' '}
        {run === null ? (
          <span></span>
        ) : (
          <span data-run="">
            <span data-track="">
              <span data-bar="" style={`width: ${run.percent}%`}></span>
            </span>
            <span>{run.text}</span>
          </span>
        )}{' '}
        {pr === null ? (
          <span></span>
        ) : pr.href === null ? (
          // No page to link to: the cell stays as narrow as it is today, and the words are still read out.
          <span class="visually-hidden">{pr.text}</span>
        ) : (
          <ExternalLink data-pr="" href={pr.href} text={pr.text} />
        )}
      </div>
      {open !== null && <LogsPanel logs={open} />}
    </li>
  );
}

function Event({ row, motion }: { row: EventRow; motion: Motion }) {
  const item = useMotion<HTMLLIElement>(motion);
  return (
    <li ref={item} data-event="" data-key={row.id} data-colour={row.project.colour} {...leavingProps(motion.leaving)}>
      <div>
        {row.time === null ? (
          <span></span>
        ) : (
          <time datetime={row.time.iso} title={row.time.exact}>
            {row.time.text}
          </time>
        )}{' '}
        <span>
          <span data-colour={row.project.colour}></span>
          {row.project.name}
        </span>{' '}
        <span data-sentence="">{words(row.sentence)}</span>
      </div>
    </li>
  );
}

function Days({ held, fresh, logs, gone }: { held: Held<HistoryItem>[]; fresh: ReadonlySet<string>; logs: ChildLogs | null; gone: (id: string) => void }) {
  const motion = (h: Held<HistoryItem>): Motion => ({ fresh: fresh.has(h.key), leaving: h.leaving, onGone: () => gone(h.id) });
  return (
    <>
      {regroup(held).map((day) => (
        <Fragment key={day.heading?.id ?? 'headless'}>
          {day.heading !== null && <Heading key={day.heading.id} day={day.heading.card.day} motion={motion(day.heading)} />}
          <ul>
            {day.rows.map((h) =>
              h.card.row.type === 'child' ? <Child key={h.id} row={h.card.row} logs={logs} motion={motion(h)} /> : <Event key={h.id} row={h.card.row} motion={motion(h)} />,
            )}
          </ul>
        </Fragment>
      ))}
    </>
  );
}

const Empty = ({ empty }: { empty: EmptyHistory }) => (
  <p>
    {empty.text}
    {empty.link !== null && (
      <>
        {' '}
        <Anchor link={empty.link} />
      </>
    )}
  </p>
);

export function HistoryPanel({ page, onOlder }: { page: LedgerPage | null; onOlder: () => void }) {
  // The keys of every item the last draw of the view held, and the items it put in the list, those leaving among them, which stay until their motion is over.
  const drawn = useRef<ReadonlySet<string> | null>(null);
  const shown = useRef<Held<HistoryItem>[]>([]);
  // The generation of that draw. Only a Live refresh keeps it: a filter move, a first or older load or a return to the page is no refresh, so it arrives and leaves nothing, and drops a row still part way through leaving at once (`hold` gets `[]` as the previous list).
  const settled = useRef<number | null>(null);
  const [, redraw] = useState(0);
  const view = page?.history.kind === 'view' ? page.history.view : null;
  const refreshed = page !== null && view !== null && settled.current === page.historyGeneration;
  const { cards, keys } = heldItems(view?.days ?? [], page?.open != null);
  const fresh = arrivals(refreshed ? drawn.current : null, keys);
  const motion = !matchMedia('(prefers-reduced-motion: reduce)').matches;
  const held = view === null ? [] : hold(refreshed ? shown.current : [], cards, motion);
  useLayoutEffect(() => {
    drawn.current = view === null ? null : new Set(cards.map((c) => c.key));
    settled.current = view === null ? null : page!.historyGeneration;
    shown.current = held;
  });
  if (page === null) return null;
  const { history } = page;
  const gone = (id: string): void => {
    shown.current = shown.current.filter((h) => h.id !== id);
    redraw((n) => n + 1);
  };
  return (
    <section aria-labelledby="history-heading" data-part="history">
      <h2 id="history-heading">History</h2>
      {history.kind === 'sentence' && <p>{history.text}</p>}
      {history.kind === 'explanation' && <Explained explanation={history.explanation} />}
      {history.kind === 'view' && (
        <>
          <Filters filters={history.view.filters} />
          {/* The last item's leaving keeps the list, and the sentence waits for it to be gone. */}
          {history.view.empty !== null && held.length === 0 && <Empty empty={history.view.empty} />}
          <Days held={held} fresh={fresh} logs={page.open} gone={gone} />
          {history.view.loadBelow !== null && <LoadMarker key={history.view.loadBelow} onOlder={onOlder} />}
          {history.view.capped !== null && <p data-capped="">{history.view.capped}</p>}
          {history.view.noOlder !== null && <p>{history.view.noOlder}</p>}
        </>
      )}
    </section>
  );
}
