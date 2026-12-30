// The Ledger's panels: the headline, the Slots, the Projects' lines, the Last 24 hours and the running Children.
// Each draws what the meaning layer says (meaning/ledger.ts) with the old page's parts, which the stylesheet keys on.

import type { ComponentChild } from 'preact';
import type { Explanation } from '../meaning/chrome.ts';
import type { ProjectLine, RunningCard, SlotItem, UsageBar } from '../meaning/ledger.ts';
import type { LedgerPage } from '../view.ts';

/** A link to a page of another site: in a new tab, which the visually-hidden words say. */
export const ExternalLink = ({ href, text, ...rest }: { href: string; text: string; 'data-pr'?: string }) => (
  <a {...rest} href={href} target="_blank" rel="noopener noreferrer">
    {text}
    <span class="visually-hidden"> (opens in a new tab)</span>
  </a>
);

export const Explained = ({ explanation }: { explanation: Explanation }) => (
  <p>{explanation.map((part) => (typeof part === 'string' ? part : <code>{part.code}</code>))}</p>
);

/** The Ledger's view when it has come; the panel draws nothing of its own before that, nor with no status file. */
const statusOf = (page: LedgerPage | null) => (page?.ledger.kind === 'view' && page.ledger.view.status.kind === 'status' ? page.ledger.view.status : null);

export function HeadlinePanel({ page }: { page: LedgerPage | null }) {
  if (page === null) return null;
  const { ledger } = page;
  if (ledger.kind === 'sentence') return <p>{ledger.text}</p>;
  const { status } = ledger.view;
  if (status.kind === 'no-status') return <p>{status.message}</p>;
  return (
    <section aria-labelledby="headline-heading" data-part="headline">
      <h2 id="headline-heading" class="visually-hidden">
        Headline
      </h2>
      <p>{status.headline}</p>
    </section>
  );
}

function Slot({ item }: { item: SlotItem }) {
  if (item.kind === 'free') return <li>{item.text}</li>;
  const text = (
    <>
      <b>{item.project.name}</b> <span>{item.work}</span>
    </>
  );
  return <li data-colour={item.project.colour}>{item.open === null ? text : <a href={item.open}>{text}</a>}</li>;
}

export function SlotsPanel({ page }: { page: LedgerPage | null }) {
  const status = statusOf(page);
  if (status === null) return null;
  return (
    <section aria-labelledby="slots-heading" data-part="slots">
      <h2 id="slots-heading" class="visually-hidden">
        Slots
      </h2>
      <ul style={`--slot-width: ${status.slots.width}ch`}>
        {status.slots.items.map((item) => (
          <Slot key={item.key} item={item} />
        ))}
      </ul>
    </section>
  );
}

const Time = ({ text, moment }: { text: string; moment: { iso: string; exact: string } | null }) =>
  moment === null ? <>{text}</> : <time datetime={moment.iso} title={moment.exact}>{text}</time>;

function Line({ line }: { line: ProjectLine }) {
  return (
    <li>
      <span data-colour={line.colour}></span> {line.href === null ? line.name : <a href={line.href}>{line.name}</a>}{' '}
      <span data-tone={line.state.tone}>{line.state.word}</span>
      {line.until !== null && (
        <>
          {' until '}
          <Time text={line.until.text} moment={line.until.moment} />
        </>
      )}
    </li>
  );
}

export function ProjectLinesPanel({ page }: { page: LedgerPage | null }) {
  const status = statusOf(page);
  if (status === null) return null;
  return (
    <section aria-labelledby="projects-heading" data-part="projects">
      <h2 id="projects-heading" class="visually-hidden">
        Projects
      </h2>
      <ul>
        {status.projects.map((line) => (
          <Line key={line.name} line={line} />
        ))}
      </ul>
    </section>
  );
}

function Bar({ bar }: { bar: UsageBar }) {
  if (bar.noData) {
    return (
      <li tabIndex={0} data-start={bar.start} data-no-data="">
        <span>{bar.label}</span>
      </li>
    );
  }
  return (
    <li tabIndex={0} data-start={bar.start}>
      <span>{bar.label}</span>
      {bar.fills.map((fill) => (
        <i key={fill.project} data-colour={fill.colour} style={`height:${fill.height.toFixed(2)}%`}></i>
      ))}
    </li>
  );
}

export function UsagePanel({ page }: { page: LedgerPage | null }) {
  if (page?.ledger.kind !== 'view') return null;
  const { usage } = page.ledger.view;
  return (
    <section aria-labelledby="last-24-hours-heading" data-part="last-24-hours">
      <h2 id="last-24-hours-heading">Last 24 hours</h2>
      {usage.kind === 'unavailable' ? (
        <Explained explanation={usage.explanation} />
      ) : (
        <>
          <p>{usage.summary}</p>
          <ol>
            {usage.bars.map((bar) => (
              <Bar key={bar.start} bar={bar} />
            ))}
          </ol>
          <div>
            {usage.axis.map((label, at) => (
              <span key={at}>{label}</span>
            ))}
          </div>
        </>
      )}
    </section>
  );
}

const WAITING_ON_CI = 'waiting on CI';

function RunLine({ card }: { card: RunningCard }) {
  const { issue, ci, since } = card;
  return (
    <span class="run-line">
      <i class="dot"></i>
      <b>{card.project.name}</b>{' '}
      <span class="issue">{issue.href === null ? issue.text : <ExternalLink href={issue.href} text={issue.text} />}</span>
      {card.kind !== null && (
        <>
          {' '}
          <em>{card.kind}</em>
        </>
      )}
      {card.progress !== null && (
        <>
          {' '}
          <span class="chip">{card.progress}</span>
        </>
      )}
      {ci !== null && (
        <>
          {' '}
          <span class="ci">{ci.href === null ? WAITING_ON_CI : <ExternalLink href={ci.href} text={WAITING_ON_CI} />}</span>
        </>
      )}
      {card.waiting !== null && (
        <>
          {' '}
          <span class="note">{card.waiting}</span>
        </>
      )}
      {since !== null && (
        <>
          {' '}
          <time class="since" datetime={since.moment.iso} title={since.moment.exact}>
            {since.text}
          </time>
        </>
      )}
    </span>
  );
}

function Card({ card }: { card: RunningCard }) {
  const line = <RunLine card={card} />;
  let body: ComponentChild = line;
  if (card.open !== null) {
    // An anchor cannot nest in the card's own link, so with an issue or CI link in the line the card's link is stretched over it from beside.
    const inner = card.issue.href !== null || card.ci?.href != null;
    body = inner ? (
      <div class="card">
        {line}
        <a class="card-open" href={card.open} aria-label="Open Child"></a>
      </div>
    ) : (
      <a href={card.open} aria-label="Open Child">
        {line}
      </a>
    );
  }
  return (
    <li data-colour={card.project.colour}>
      {body}
      {card.peek !== null && <pre class="peek">{card.peek}</pre>}
    </li>
  );
}

export function RunningPanel({ page }: { page: LedgerPage | null }) {
  const status = statusOf(page);
  if (status === null) return null;
  const { cards, empty, unavailable } = status.running;
  return (
    <section aria-labelledby="running-heading" data-part="running">
      <h2 id="running-heading">Running</h2>
      {empty !== null ? (
        <p>{empty}</p>
      ) : (
        <>
          <ul>
            {cards.map((card, at) => (
              <Card key={card.key ?? `#${at}`} card={card} />
            ))}
          </ul>
          {unavailable !== null && <Explained explanation={unavailable} />}
        </>
      )}
    </section>
  );
}

