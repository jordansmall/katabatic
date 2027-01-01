// The Ledger's History panel: the filters, the finished Children and the Projects' own events by day, or why there are none.

import { Fragment } from 'preact';
import { useEffect, useRef } from 'preact/hooks';
import type { ChildRow, EmptyHistory, EventRow, HistoryDay, HistoryFilters } from '../meaning/history.ts';
import type { ChildLogs } from '../meaning/child.ts';
import type { Link } from '../meaning/sentences.ts';
import type { LedgerPage } from '../view.ts';
import { LogsPanel } from './child.tsx';
import { words } from './events.tsx';
import { Explained } from './ledger.tsx';
import { ExternalLink } from './links.tsx';
import { spaced } from './header.tsx';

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
  const { issue, kind, log } = work;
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
    </>
  );
  return log === null ? <span>{text}</span> : <a data-open="" href={log.href} aria-label={log.text}>{text}</a>;
}

function Child({ row, logs }: { row: ChildRow; logs: ChildLogs | null }) {
  const { time, outcome, run, pr } = row;
  const open = row.work.log?.shown === true ? logs : null;
  return (
    <li class={open === null ? undefined : 'open'} data-tone={row.tone} data-colour={row.project.colour}>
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

function Event({ row }: { row: EventRow }) {
  return (
    <li data-event="" data-colour={row.project.colour}>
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

function Days({ days, logs }: { days: HistoryDay[]; logs: ChildLogs | null }) {
  return (
    <>
      {days.map((day) => (
        <Fragment key={day.key}>
          <h3>{day.heading}</h3>
          <ul>{day.rows.map((row, at) => (row.type === 'child' ? <Child key={row.id ?? `#${at}`} row={row} logs={logs} /> : <Event key={row.id} row={row} />))}</ul>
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

/** How far below the view the end of History starts a load. */
const LOAD_MARGIN = '400px';

/**
 * An empty marker after the last row that asks for the next older page when it comes near the view. An observer
 * reports only a change of intersection, so the marker is keyed by the last Child: each load mounts a fresh
 * one, which reports at once and so fills a page that is still short. It is neither focusable nor announced.
 */
function LoadMarker({ onOlder }: { onOlder: () => void }) {
  const element = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = element.current;
    if (el === null) return;
    let observer: IntersectionObserver | null = null;
    // Watching again on return to the tab reports afresh a marker that stayed in range while no load was made.
    const watch = (): void => {
      observer?.disconnect();
      observer = null;
      if (document.visibilityState !== 'visible') return;
      observer = new IntersectionObserver((entries) => entries.some((entry) => entry.isIntersecting) && onOlder(), { rootMargin: LOAD_MARGIN });
      observer.observe(el);
    };
    watch();
    document.addEventListener('visibilitychange', watch);
    return () => {
      document.removeEventListener('visibilitychange', watch);
      observer?.disconnect();
    };
  }, [onOlder]);
  return <div ref={element} aria-hidden="true" data-load-older="" />;
}

export function HistoryPanel({ page, onOlder }: { page: LedgerPage | null; onOlder: () => void }) {
  if (page === null) return null;
  const { history } = page;
  return (
    <section aria-labelledby="history-heading" data-part="history">
      <h2 id="history-heading">History</h2>
      {history.kind === 'sentence' && <p>{history.text}</p>}
      {history.kind === 'explanation' && <Explained explanation={history.explanation} />}
      {history.kind === 'view' && (
        <>
          <Filters filters={history.view.filters} />
          {history.view.empty !== null && <Empty empty={history.view.empty} />}
          <Days days={history.view.days} logs={page.open} />
          {history.view.loadBelow !== null && <LoadMarker key={history.view.loadBelow} onOlder={onOlder} />}
          {history.view.capped !== null && <p data-capped="">{history.view.capped}</p>}
          {history.view.noOlder !== null && <p>{history.view.noOlder}</p>}
        </>
      )}
    </section>
  );
}
