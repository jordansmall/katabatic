// The Projects page's panels: the Pool's settings, and a card for each Project.

import type { ComponentChild } from 'preact';
import { useEffect, useRef, useState } from 'preact/hooks';
import { copyText } from '../data/copy.ts';
import type { Pending } from '../data/requests.ts';
import { CONTROLS, requestMark, type RequestKind } from '../meaning/actions.ts';
import { COPY, type Fact, type Part, type ProjectCard, type Settings } from '../meaning/projects.ts';
import type { ProjectsPage } from '../view.ts';

const Anchor = ({ href, text }: { href: string; text: string }) => <a href={href}>{text}</a>;

function Piece({ part }: { part: Part }): ComponentChild {
  if (typeof part === 'string') return part;
  if ('moment' in part) {
    return (
      <time datetime={part.moment.iso} title={part.moment.exact}>
        {part.moment.text}
      </time>
    );
  }
  return <code title={part.title}>{part.code}</code>;
}

const FactLine = ({ fact }: { fact: Fact }) => (
  <li>
    {fact.map((part) => (
      <Piece part={part} />
    ))}
  </li>
);

/** Puts `text` on the clipboard and says so for a moment; a clipboard that is not there leaves the word alone. */
function CopyButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => void (timer.current !== null && clearTimeout(timer.current)), []);
  const copy = (): void => {
    void copyText(navigator.clipboard, text).then((done) => {
      if (!done) return;
      setCopied(true);
      if (timer.current !== null) clearTimeout(timer.current);
      timer.current = setTimeout(() => setCopied(false), COPY.doneForMs);
    });
  };
  return (
    <button type="button" class="copy" onClick={copy}>
      {copied ? COPY.done : COPY.idle}
    </button>
  );
}

const SettingsBlock = ({ settings }: { settings: Settings }) => (
  <div class="settings">
    <p>{settings.sentence}</p>
    <pre>{settings.snippet}</pre>
    <CopyButton text={settings.snippet} />
  </div>
);

/** What the cards need to offer check now and try again: where each Project's Request has got to, and how to ask. */
export type RequestsView = { stages: ReadonlyMap<string, Pending>; ask: (kind: RequestKind, project: string) => void };

// Line drawings in the text colour; the button's name is its aria-label, so the drawing says nothing.
const GLYPHS: Record<RequestKind, { name: string; drawing: ComponentChild }> = {
  'check-now': {
    name: CONTROLS.checkNow,
    drawing: (
      <>
        <path d="M13 8a5 5 0 1 1-1.8-3.8" />
        <path d="M12.5 1.5v3h-3" />
      </>
    ),
  },
  'try-again': {
    name: CONTROLS.tryAgain,
    drawing: (
      <>
        <path d="M3 3.5v9l7-4.5z" fill="currentColor" />
        <path d="M13 3v10" />
      </>
    ),
  },
};

/**
 * The Project's request controls, or while its Request waits on Katabatic the pending mark in their place. The mark's
 * element is always there, so a screen reader hears what is put in it; a settled mark stays beside the controls.
 */
function RequestActions({ card, requests }: { card: ProjectCard; requests: RequestsView }) {
  const pending = requests.stages.get(card.name);
  const mark = pending === undefined ? null : requestMark(pending.kind, card.name, pending.stage);
  return (
    <>
      {mark?.busy !== true && (
        <div class="project-actions">
          {card.requests.map((kind) => (
            <button type="button" class="glyph" aria-label={GLYPHS[kind].name} onClick={() => requests.ask(kind, card.name)}>
              <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                {GLYPHS[kind].drawing}
              </svg>
            </button>
          ))}
        </div>
      )}
      <p class="request-mark" role="status" data-tone={mark?.tone} data-busy={mark?.busy ? 'true' : undefined}>
        {mark?.text}
      </p>
    </>
  );
}

function Card({ card, requests }: { card: ProjectCard; requests: RequestsView | null }) {
  return (
    <article class="project" id={card.id ?? undefined} data-part="project" data-colour={card.colour}>
      <h2>
        {card.name} <span data-tone={card.state.tone}>{card.state.word}</span>
      </h2>
      {requests !== null && <RequestActions card={card} requests={requests} />}
      {card.facts.length > 0 && (
        <ul class="facts">
          {card.facts.map((fact) => (
            <FactLine fact={fact} />
          ))}
        </ul>
      )}
      {card.settings !== null && <SettingsBlock settings={card.settings} />}
      {card.links !== null && (
        <p class="links">
          <Anchor {...card.links.history} /> <Anchor {...card.links.events} />
        </p>
      )}
    </article>
  );
}

/** The Pool's settings; nothing while the page has no cards to say them beside. */
export function PoolPanel({ page }: { page: ProjectsPage | null }) {
  if (page?.kind !== 'view' || page.view.kind !== 'cards') return null;
  return (
    <section aria-label="Pool">
      <SettingsBlock settings={page.view.pool} />
    </section>
  );
}

/** The cards, or the sentence that stands in for them. */
export function ProjectsPanel({ page, requests }: { page: ProjectsPage | null; requests: RequestsView | null }) {
  if (page === null) return null;
  if (page.kind === 'sentence') return <p>{page.text}</p>;
  if (page.view.kind === 'no-status') {
    return (
      <>
        <p>{page.view.message}</p>
        {page.view.raw !== null && <pre>{page.view.raw}</pre>}
      </>
    );
  }
  return (
    <section aria-label="Projects">
      <div class="projects">
        {page.view.cards.map((card) => (
          <Card key={card.name} card={card} requests={requests} />
        ))}
      </div>
    </section>
  );
}
