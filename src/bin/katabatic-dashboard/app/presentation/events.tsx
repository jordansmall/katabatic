// The Events page's main: the filters, the feed as days of rows, or why there is none.

import { Fragment, type ComponentChild } from 'preact';
import {
  HOST,
  type Day,
  type Detail,
  type EmptyFeed,
  type EventRow,
  type FilterLink,
  type Filters,
  type RawRow,
} from '../meaning/events-page.ts';
import type { Link, Phrase } from '../meaning/sentences.ts';
import type { Feed } from '../view.ts';
import { spaced } from './header.tsx';

const Anchor = ({ link }: { link: Link }) => <a href={link.href}>{link.text}</a>;

const words = (phrase: Phrase): ComponentChild[] =>
  phrase.map((word) => (typeof word === 'string' ? word : <Anchor link={word} />));

function FilterNav({ filters }: { filters: Filters }) {
  const project = (link: FilterLink) => (
    <a key={link.href} href={link.href} aria-current={link.current ? 'true' : undefined}>
      {link.text}
    </a>
  );
  return (
    <nav aria-label={filters.label}>
      {spaced([
        ...filters.projects.map(project),
        ...(filters.kind === null
          ? []
          : [
              <>
                <span>{filters.kind.text}</span> <Anchor link={filters.kind.clear} />
              </>,
            ]),
        <Anchor link={filters.routine} />,
      ])}
    </nav>
  );
}

function Details({ details, line }: { details: Detail[]; line: string | null }) {
  if (details.length === 0 && line === null) return null;
  return (
    <details>
      <summary>details</summary>
      <p>
        {line !== null && <code>{line}</code>}
        {line !== null && details.length > 0 && <br />}
        {details.flatMap(({ key, value, href }, at) => [
          ...(at === 0 ? [] : [<br />]),
          `${key}: `,
          href === undefined ? value : <a href={href}>{value}</a>,
        ])}
      </p>
    </details>
  );
}

function Event({ row }: { row: EventRow }) {
  const { time, project } = row;
  return (
    <li class="event" data-colour={project?.colour}>
      <div>
        {time === null ? (
          <span></span>
        ) : (
          <time datetime={time.iso} title={time.exact}>
            {time.text}
          </time>
        )}{' '}
        {project === null ? (
          <span>{HOST}</span>
        ) : (
          <span data-project="">
            <span data-colour={project.colour}></span>
            {project.name}
          </span>
        )}{' '}
        <span data-sentence="" data-tone={row.tone ?? undefined}>
          {words(row.sentence)}
        </span>{' '}
        <span>{row.slot}</span>
      </div>
      <Details details={row.details} line={row.line} />
    </li>
  );
}

const Raw = ({ row }: { row: RawRow }) => (
  <li class="raw">
    {row.why} <code>{row.line}</code>
  </li>
);

function Days({ days }: { days: Day[] }) {
  return (
    <>
      {days.map((day) => (
        // Keyed by what the data names, never by place, so a new row at the top moves nothing that is open or focused.
        <Fragment key={day.key}>
          <h3>{day.heading}</h3>
          <ul>{day.rows.map((row) => (row.type === 'event' ? <Event key={row.id} row={row} /> : <Raw key={row.id} row={row} />))}</ul>
        </Fragment>
      ))}
    </>
  );
}

function Empty({ empty }: { empty: EmptyFeed }) {
  return (
    <>
      {empty.filters !== null && <FilterNav filters={empty.filters} />}
      <p>
        {empty.text}
        {empty.link !== null && (
          <>
            {' '}
            <Anchor link={empty.link} />
          </>
        )}
      </p>
    </>
  );
}

/** `current` is whether what is drawn is what the server last said; it is marked when it is not. */
export function EventsMain({ feed, current }: { feed: Feed; current: boolean }) {
  return (
    <main data-current={current ? undefined : 'false'}>
      <h1 class="visually-hidden" tabIndex={-1}>Events</h1>
      {feed.kind === 'sentence' && <p>{feed.text}</p>}
      {feed.kind === 'explanation' && (
        <p>{feed.explanation.map((part) => (typeof part === 'string' ? part : <code>{part.code}</code>))}</p>
      )}
      {feed.kind === 'feed' &&
        (feed.view.empty !== null ? (
          <Empty empty={feed.view.empty} />
        ) : (
          <>
            {feed.view.filters !== null && <FilterNav filters={feed.view.filters} />}
            <section aria-labelledby="events-heading" data-part="events">
              <h2 id="events-heading">Events</h2>
              <Days days={feed.view.days} />
              {feed.view.older !== null && (
                <p>
                  <Anchor link={feed.view.older} />
                </p>
              )}
            </section>
          </>
        ))}
    </main>
  );
}
