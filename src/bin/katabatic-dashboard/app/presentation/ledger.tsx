// The Ledger's panels: the headline, the Slots, the Projects' lines, the Last 24 hours and the running Children.
// Each draws what the meaning layer says (meaning/ledger.ts) with the old page's parts, which the stylesheet keys on.

import type { ComponentChild } from 'preact';
import { useLayoutEffect, useRef, useState } from 'preact/hooks';
import { requestMark } from '../meaning/actions.ts';
import type { Explanation } from '../meaning/chrome.ts';
import type { ChildLogs } from '../meaning/child.ts';
import { holderChanged, type ProjectLine, type RunningCard, type SlotItem, type UsageBar } from '../meaning/ledger.ts';
import type { LedgerPage } from '../view.ts';
import { arrivals, arrive, type Held, hold, leave } from './arrival.ts';
import { LogsPanel } from './child.tsx';
import { ExternalLink } from './links.tsx';
import type { RequestsView } from './projects.tsx';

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

const slotText = (item: SlotItem & { kind: 'busy' }) => (
  <>
    <b>{item.project.name}</b> <span>{item.work}</span>
  </>
);

/** A fading-in card carries `data-key` and `data-fade`, which the stylesheet's animation rules match. */
function Slot({ item, fading }: { item: SlotItem; fading: boolean }) {
  const fade = fading ? { 'data-key': item.key, 'data-fade': 'in' } : {};
  if (item.kind === 'free') return <li {...fade}>{item.text}</li>;
  const text = slotText(item);
  return (
    <li data-colour={item.project.colour} {...fade}>
      {item.open === null ? text : <a href={item.open}>{text}</a>}
    </li>
  );
}

/** Longer than the fade: the end of a fade that never reports one (a hidden tab, an animation cancelled). */
const FADE_CEILING_MS = 500;

/**
 * The old card, drawn over the new one as it fades out. A sibling of the list, not inside the new card, because opacity
 * multiplies down a tree. It is aria-hidden and inert so the new card's link and name are the only ones.
 */
function Outgoing({ item, at, ended }: { item: SlotItem; at: number; ended: () => void }) {
  const copy = useRef<HTMLDivElement | null>(null);
  useLayoutEffect(() => {
    const el = copy.current!;
    const section = el.parentElement!;
    const card = section.querySelector('ul')!.children[at]!.getBoundingClientRect();
    const origin = section.getBoundingClientRect();
    Object.assign(el.style, { left: `${card.left - origin.left}px`, top: `${card.top - origin.top}px`, width: `${card.width}px`, height: `${card.height}px` });
    // Under reduced motion the stylesheet runs no animation, so there is nothing to wait for: swap at once.
    if (el.getAnimations().length === 0) {
      el.style.display = 'none';
      ended();
      return;
    }
    const ceiling = setTimeout(ended, FADE_CEILING_MS);
    return () => clearTimeout(ceiling);
  }, []);
  return (
    <div ref={copy} aria-hidden="true" inert data-key={item.key} data-fade="out" data-colour={item.kind === 'busy' ? item.project.colour : undefined} onAnimationEnd={ended} onAnimationCancel={ended}>
      {item.kind === 'free' ? item.text : <a>{slotText(item)}</a>}
    </div>
  );
}

type Fade = { id: number; from: SlotItem };

/**
 * Cards are keyed by Slot number so a holder change is detected against what this panel last drew. An undrawn panel
 * forgets that, so the first draw and a return from another page do not fade.
 */
export function SlotsPanel({ page }: { page: LedgerPage | null }) {
  const status = statusOf(page);
  const drawn = useRef(new Map<string, SlotItem>());
  const fades = useRef(new Map<string, Fade>());
  const made = useRef(0);
  const [, redraw] = useState(0);
  if (status === null) {
    drawn.current.clear();
    fades.current.clear();
    return null;
  }
  const { items } = status.slots;
  for (const item of items) {
    const before = drawn.current.get(item.key);
    if (before !== undefined && holderChanged(before, item)) fades.current.set(item.key, { id: ++made.current, from: before });
  }
  drawn.current = new Map(items.map((item) => [item.key, item]));
  for (const key of fades.current.keys()) if (!drawn.current.has(key)) fades.current.delete(key);
  const end = (key: string, fade: Fade): void => {
    if (fades.current.get(key) !== fade) return;
    fades.current.delete(key);
    redraw((n) => n + 1);
  };
  return (
    <section aria-labelledby="slots-heading" data-part="slots">
      <h2 id="slots-heading" class="visually-hidden">
        Slots
      </h2>
      <ul style={`--slot-width: ${status.slots.width}ch`}>
        {items.map((item) => (
          <Slot key={item.key} item={item} fading={fades.current.has(item.key)} />
        ))}
      </ul>
      {items.flatMap((item, at) => {
        const fade = fades.current.get(item.key);
        return fade === undefined ? [] : [<Outgoing key={fade.id} item={fade.from} at={at} ended={() => end(item.key, fade)} />];
      })}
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

function RunLine({ card, abort }: { card: RunningCard; abort: ComponentChild }) {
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

function Card({ card, requests, logs, fresh, leaving, onGone }: { card: RunningCard; requests: RequestsView | null; logs: ChildLogs | null; fresh: boolean; leaving: boolean; onGone: () => void }) {
  const item = useRef<HTMLLIElement>(null);
  // Only the draw that adds the card arrives it, and only the one that keeps it leaving starts the leave: both are read on mounting, and a later draw of the card is an update.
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
  const abort = useAbort(card, requests);
  const line = <RunLine card={card} abort={abort.glyph} />;
  let body: ComponentChild = line;
  if (card.log !== null) {
    // An anchor cannot nest in the card's own link, so with an issue, CI link or Abort button in the line the card's link is stretched over it from beside.
    const inner = card.issue.href !== null || card.ci?.href != null || abort.glyph !== null;
    body = inner ? (
      <div class="card">
        {line}
        <a class="card-open" href={card.log.href} aria-label={card.log.text} data-toggle=""></a>
      </div>
    ) : (
      <a href={card.log.href} aria-label={card.log.text} data-toggle="">
        {line}
      </a>
    );
  }
  // The open logs show what the peek would, so it stays mounted but hidden: the close measures it, and it is not
  // read twice. `logs` and the old query last through the fold-up, so it shows again after it.
  const opened = card.log?.shown === true && logs !== null;
  return (
    <li ref={item} data-key={card.key ?? undefined} data-colour={card.project.colour} inert={leaving} aria-hidden={leaving ? 'true' : undefined}>
      {body}
      {card.peek !== null && <pre class="peek" hidden={opened}>{card.peek}</pre>}
      {opened && <LogsPanel logs={logs} />}
      {abort.mark}
      {abort.dialog}
    </li>
  );
}

export function RunningPanel({ page, requests }: { page: LedgerPage | null; requests: RequestsView | null }) {
  // The keys the last draw with a status held. `null` until a draw with a status, and again while the status
  // is missing, so that a first draw, a Ledger come to from another page, or a section back from a gap
  // arrives nothing.
  const drawn = useRef<ReadonlySet<string> | null>(null);
  // The cards the last such draw put in the list, those leaving among them, which stay until their motion is over.
  const shown = useRef<Held<RunningCard>[]>([]);
  const [, redraw] = useState(0);
  const status = statusOf(page);
  const keys = status?.running.cards.map((card, at) => card.key ?? `#${at}`) ?? [];
  // A keyless card's key is its place, which shifts when an earlier card goes: it is no identity to arrive or leave by.
  const fresh = arrivals(drawn.current, keys.filter((_, at) => status?.running.cards[at].key !== null));
  const logs = page?.open ?? null;
  const motion = !matchMedia('(prefers-reduced-motion: reduce)').matches;
  const held =
    status === null
      ? []
      : hold(
          shown.current,
          // `opened` is what removes a card without a fade, so a keyless card goes at once too.
          status.running.cards.map((card, at) => ({ key: keys[at], card, opened: card.key === null || (card.log?.shown === true && logs !== null) })),
          motion,
        );
  useLayoutEffect(() => {
    drawn.current = status === null ? null : new Set(keys);
    shown.current = held;
  });
  if (status === null) return null;
  const { empty, unavailable } = status.running;
  const gone = (id: string): void => {
    shown.current = shown.current.filter((h) => h.id !== id);
    redraw((n) => n + 1);
  };
  return (
    <section aria-labelledby="running-heading" data-part="running">
      <h2 id="running-heading">Running</h2>
      {/* The last card's leaving keeps the list, and the sentence waits for it to be gone. */}
      {empty !== null && held.length === 0 ? (
        <p>{empty}</p>
      ) : (
        <>
          <ul>
            {held.map((h) => (
              <Card key={h.id} card={h.card} requests={requests} logs={logs} fresh={fresh.has(h.key)} leaving={h.leaving} onGone={() => gone(h.id)} />
            ))}
          </ul>
          {unavailable !== null && <Explained explanation={unavailable} />}
        </>
      )}
    </section>
  );
}
