// The Projects page's panels: the Pool's settings, and a card for each Project.

import type { ComponentChild } from 'preact';
import { useEffect, useRef, useState } from 'preact/hooks';
import { copyText } from '../data/copy.ts';
import type { PauseState } from '../data/pauses.ts';
import type { Pending } from '../data/requests.ts';
import { CONTROLS, PAUSE_LENGTH, pauseMark, requestMark, statusMark, type PauseAction, type ProjectRequestKind, type RequestKind } from '../meaning/actions.ts';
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

/** What the cards need to offer pause and resume: where each Project's has got to, the length typed, and how to change. */
export type PausesView = {
  stages: ReadonlyMap<string, PauseState>;
  lengths: ReadonlyMap<string, string>;
  type: (project: string, text: string) => void;
  change: (action: PauseAction, project: string) => void;
};

/** What the cards need to offer their actions: where each Project's Request has got to, and how to ask; and its pauses. */
export type RequestsView = {
  stages: ReadonlyMap<string, Pending>;
  /** Where each running Child's abort has got to, by the Child's id. */
  aborts: ReadonlyMap<string, Pending>;
  /** Asks for a Request: `target` is a Project's name, or a Child's id for abort. */
  ask: (kind: RequestKind, target: string) => void;
  pauses: PausesView;
};

// Line drawings in the text colour; the button's name is its aria-label, so the drawing says nothing.
const GLYPHS: Record<ProjectRequestKind, { name: string; drawing: ComponentChild }> = {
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
 * The pause length and the pause or resume button. The one button stays where it is as it changes from one to the
 * other, so a keyboard user's focus does; the form is submitted with Enter, which moves focus to the button first, as
 * the length's input is gone by the time the pause is done.
 */
function PauseControls({ card, action, pauses, busy }: { card: ProjectCard; action: PauseAction; pauses: PausesView; busy: boolean }) {
  const button = useRef<HTMLButtonElement>(null);
  const hint = `pause-hint-${encodeURIComponent(card.name)}`;
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        button.current?.focus();
        pauses.change(action, card.name);
      }}
    >
      {action === 'pause' && (
        <>
          <label>
            {PAUSE_LENGTH.label}{' '}
            <input
              type="text"
              value={pauses.lengths.get(card.name) ?? ''}
              placeholder={PAUSE_LENGTH.example}
              aria-describedby={hint}
              autocomplete="off"
              onInput={(event) => pauses.type(card.name, event.currentTarget.value)}
            />
          </label>
          <small class="hint" id={hint}>
            {PAUSE_LENGTH.hint}
          </small>
        </>
      )}
      <button type="submit" ref={button} aria-disabled={busy ? 'true' : undefined}>
        {CONTROLS[action]}
      </button>
    </form>
  );
}

/**
 * The Project's controls: while an action waits on an answer they stay where they are, marked unavailable, so that
 * keyboard focus is not lost. The status region is always there, so a screen reader hears what is put in it; a settled
 * mark stays beside the controls.
 */
function ProjectActions({ card, requests }: { card: ProjectCard; requests: RequestsView }) {
  const pending = requests.stages.get(card.name);
  const pausing = requests.pauses.stages.get(card.name);
  const asked = pending === undefined ? null : requestMark(pending.kind, card.name, pending.stage);
  const paused = pausing === undefined ? null : pauseMark(pausing.action, card.name, pausing.stage);
  const mark = statusMark([asked, paused]);
  return (
    <>
      <div class="project-actions">
        {card.requests.map((kind) => (
          <button
            type="button"
            class="glyph"
            aria-label={GLYPHS[kind].name}
            aria-disabled={asked?.busy ? 'true' : undefined}
            onClick={() => requests.ask(kind, card.name)}
          >
            <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              {GLYPHS[kind].drawing}
            </svg>
          </button>
        ))}
        {card.pause !== null && <PauseControls card={card} action={card.pause} pauses={requests.pauses} busy={paused?.busy === true} />}
      </div>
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
      {requests !== null && <ProjectActions card={card} requests={requests} />}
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
