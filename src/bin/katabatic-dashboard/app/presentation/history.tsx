// The Ledger's History panel: the filters, the finished Children and the Projects' own events by day, or why there are none.

import { Fragment } from 'preact';
import type { ChildRow, EmptyHistory, EventRow, HistoryDay, HistoryFilters } from '../meaning/history.ts';
import type { ChildLogs } from '../meaning/child.ts';
import type { Link } from '../meaning/sentences.ts';
import type { LedgerPage } from '../view.ts';
import { LogsPanel } from './child.tsx';
import { words } from './events.tsx';
import { ExternalLink, Explained } from './ledger.tsx';
import { spaced } from './header.tsx';
import { ChildPageLink, InlineLead, useHoverCard, variant } from './prototype-child-quick-view.tsx';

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

function Child({ row, logs, page }: { row: ChildRow; logs: ChildLogs | null; page: LedgerPage }) {
  const { time, outcome, run, pr } = row;
  const open = row.work.log?.shown === true ? logs : null;
  const hover = useHoverCard(row.work.log === null ? null : row.id);
  return (
    <li class={open === null ? undefined : 'open'} data-tone={row.tone} data-colour={row.project.colour} {...hover.handlers}>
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
        )}{' '}
        <ChildPageLink id={row.work.log === null ? null : row.id} />
      </div>
      {hover.card}
      {open !== null && variant() !== 'B' && <LogsPanel logs={open} lead={variant() === 'A' ? <InlineLead view={page.openView} id={page.openId} /> : undefined} />}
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

function Days({ days, logs, page }: { days: HistoryDay[]; logs: ChildLogs | null; page: LedgerPage }) {
  return (
    <>
      {days.map((day) => (
        <Fragment key={day.key}>
          <h3>{day.heading}</h3>
          <ul>{day.rows.map((row, at) => (row.type === 'child' ? <Child key={row.id ?? `#${at}`} row={row} logs={logs} page={page} /> : <Event key={row.id} row={row} />))}</ul>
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

export function HistoryPanel({ page }: { page: LedgerPage | null }) {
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
          <Days days={history.view.days} logs={page.open} page={page} />
          {history.view.capped !== null && <p data-capped="">{history.view.capped}</p>}
          {history.view.older !== null && (
            <p>
              <a data-older="" href={history.view.older.href}>
                {history.view.older.text}
              </a>
            </p>
          )}
          {history.view.noOlder !== null && <p>{history.view.noOlder}</p>}
        </>
      )}
    </section>
  );
}
