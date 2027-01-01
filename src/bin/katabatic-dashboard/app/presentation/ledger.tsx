// The Ledger's panels: the headline, the Slots, the Projects' lines, the Last 24 hours and the running Children.
// Each draws what the meaning layer says (meaning/ledger.ts) with the old page's parts, which the stylesheet keys on.

import type { ComponentChild } from 'preact';
import { useRef } from 'preact/hooks';
import { requestMark } from '../meaning/actions.ts';
import type { Explanation } from '../meaning/chrome.ts';
import type { ChildLogs } from '../meaning/child.ts';
import type { ProjectLine, RunningCard, SlotItem, UsageBar } from '../meaning/ledger.ts';
import type { LedgerPage } from '../view.ts';
import { LogsPanel } from './child.tsx';
import { ChildPageLink, InlineLead, useHoverCard, variant } from './prototype-child-quick-view.tsx';
import type { RequestsView } from './projects.tsx';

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

/** The Abort glyph, drawn like the Project actions' glyphs: its name is its aria-label, so the drawing says nothing. */
const AbortGlyph = ({ glyph, busy, onOpen }: { glyph: { current: HTMLButtonElement | null }; busy: boolean; onOpen: () => void }) => (
  <button type="button" class="glyph" aria-label="Abort" aria-disabled={busy ? 'true' : undefined} ref={(button) => void (glyph.current = button)} onClick={onOpen}>
    <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
      <path d="M2.5 4h11M6 4V2.5h4V4" />
      <path d="M3.75 4l.75 9.5h7l.75-9.5" />
      <path d="M6.5 7v3.5M9.5 7v3.5" />
    </svg>
  </button>
);

function RunLine({ card, abort: glyph }: { card: RunningCard; abort: ComponentChild }) {
  const page = card.log === null ? null : <ChildPageLink id={card.key} />;
  const abort = page === null ? glyph : <>{page}{glyph}</>;
  const { issue, ci, since } = card;
  const timer =
    since === null ? null : (
      <time class="since" datetime={since.moment.iso} title={since.moment.exact}>
        {since.text}
      </time>
    );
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
      {abort === null ? (
        timer !== null && <> {timer}</>
      ) : (
        // Timer and Abort wrap as one, so a wrapped line keeps Abort at its end beside the timer.
        <>
          {' '}
          <span class="run-end">
            {timer}
            {abort}
          </span>
        </>
      )}
    </span>
  );
}

/**
 * The card's Abort: a glyph in the run line, and the dialog that asks again before anything is sent. The dialog is
 * opened from script, as the `command` attributes are missing from Safari before 26.2. Whether it is open is the
 * browser's, so the card's redraws leave it as it is; shutting it, by Escape too, hands focus back to the glyph.
 */
function useAbort(card: RunningCard, requests: RequestsView | null): { glyph: ComponentChild; dialog: ComponentChild; mark: ComponentChild } {
  const glyph = useRef<HTMLButtonElement | null>(null);
  const dialog = useRef<HTMLDialogElement | null>(null);
  const id = card.abortOffer;
  if (id === null || requests === null) return { glyph: null, dialog: null, mark: null };
  const pending = requests.aborts.get(id);
  const mark = pending === undefined ? null : requestMark(pending.kind, id, pending.stage);
  const shut = (): void => dialog.current?.close();
  return {
    glyph: <AbortGlyph glyph={glyph} busy={mark?.busy === true} onOpen={() => mark?.busy !== true && dialog.current?.showModal()} />,
    dialog: (
      <dialog ref={dialog} aria-label={`Abort ${id}`} onClose={() => glyph.current?.focus()}>
        <p>The Child stops mid-work, cleans up its Boxes and hands the issue back for another run. This can't be taken back.</p>
        <form
          onSubmit={(event) => {
            event.preventDefault();
            shut();
            requests.ask('abort', id);
          }}
        >
          <button type="submit">Abort this Child</button>
          <button type="button" onClick={shut}>
            Cancel
          </button>
        </form>
      </dialog>
    ),
    mark: (
      <p class="request-mark" role="status" data-tone={mark?.tone} data-busy={mark?.busy ? 'true' : undefined}>
        {mark?.text}
      </p>
    ),
  };
}

function Card({ card, requests, logs, page }: { card: RunningCard; requests: RequestsView | null; logs: ChildLogs | null; page: LedgerPage | null }) {
  const abort = useAbort(card, requests);
  const hover = useHoverCard(card.log === null ? null : card.key);
  const line = <RunLine card={card} abort={abort.glyph} />;
  let body: ComponentChild = line;
  if (card.log !== null) {
    // PROTOTYPE: the Child page link is always in the line, so the card's link is always stretched from beside.
    const inner = true;
    body = inner ? (
      <div class="card">
        {line}
        <a class="card-open" href={card.log.href} aria-label={card.log.text}></a>
      </div>
    ) : (
      <a href={card.log.href} aria-label={card.log.text}>
        {line}
      </a>
    );
  }
  return (
    <li data-colour={card.project.colour} class={card.log?.shown === true ? 'proto-selected' : undefined} {...hover.handlers}>
      {body}
      {hover.card}
      {card.peek !== null && <pre class="peek">{card.peek}</pre>}
      {abort.mark}
      {abort.dialog}
      {card.log?.shown === true && logs !== null && variant() !== 'B' && (
        <LogsPanel logs={logs} lead={variant() === 'A' ? <InlineLead view={page?.openView ?? null} id={page?.openId ?? null} running /> : undefined} />
      )}
    </li>
  );
}

export function RunningPanel({ page, requests }: { page: LedgerPage | null; requests: RequestsView | null }) {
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
              <Card key={card.key ?? `#${at}`} card={card} requests={requests} logs={page?.open ?? null} page={page} />
            ))}
          </ul>
          {unavailable !== null && <Explained explanation={unavailable} />}
        </>
      )}
    </section>
  );
}

