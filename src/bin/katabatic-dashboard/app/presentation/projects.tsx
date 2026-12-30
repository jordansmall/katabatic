// The Projects page's panels: the Pool's settings, and a card for each Project.

import type { ComponentChild } from 'preact';
import { useEffect, useRef, useState } from 'preact/hooks';
import { copyText } from '../data/copy.ts';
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

function Card({ card }: { card: ProjectCard }) {
  return (
    <article class="project" id={card.id ?? undefined} data-part="project" data-colour={card.colour}>
      <h2>
        {card.name} <span data-tone={card.state.tone}>{card.state.word}</span>
      </h2>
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
export function ProjectsPanel({ page }: { page: ProjectsPage | null }) {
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
          <Card key={card.name} card={card} />
        ))}
      </div>
    </section>
  );
}
