// The Child page's panels: the Child's facts, the Box image's events, and the open Child's logs.
// Each draws what the meaning layer says of the Child and never fetches; the log text is drawn into the
// elements this leaves empty, by whatever follows the log.

import { Fragment, type ComponentChild } from 'preact';
import type { ChildFact, ImageBuildRow, LogBody } from '../meaning/child.ts';
import type { Link, Phrase } from '../meaning/sentences.ts';
import type { ChildPage } from '../view.ts';

const words = (phrase: Phrase): ComponentChild[] =>
  phrase.map((word) => (typeof word === 'string' ? word : <a href={word.href}>{word.text}</a>));

function FactValue({ fact }: { fact: ChildFact }) {
  switch (fact.kind) {
    case 'project':
      return (
        <dd>
          <span data-colour={fact.colour}></span>
          {fact.text}
        </dd>
      );
    case 'outcome':
      return (
        <dd data-outcome="" data-tone={fact.tone ?? undefined}>
          {fact.text}
        </dd>
      );
    case 'time':
      return (
        <dd>
          {fact.moment === null ? (
            fact.text
          ) : (
            <time datetime={fact.moment.iso} title={fact.moment.exact}>
              {fact.text}
            </time>
          )}
        </dd>
      );
    case 'text':
      return <dd>{fact.text}</dd>;
  }
}

/** The Child's facts as the Child's own section; before they are known, the word that says why not. */
export function ChildFactsPanel({ page }: { page: ChildPage | null }) {
  if (page === null || page.kind === 'missing') return null;
  if (page.kind === 'sentence') return <p>{page.text}</p>;
  const { label, colour, facts } = page.view;
  return (
    <section aria-label={label} data-part="child" data-colour={colour}>
      <dl>
        {facts.map((fact) => (
          <Fragment key={fact.label}>
            <dt>{fact.label}</dt>
            <FactValue fact={fact} />
          </Fragment>
        ))}
      </dl>
    </section>
  );
}

const ImageBuild = ({ row }: { row: ImageBuildRow }) => (
  <li data-event="">
    {row.time !== null && (
      <>
        <time datetime={row.time.iso} title={row.time.exact}>
          {row.time.text}
        </time>{' '}
      </>
    )}
    <span data-sentence="">{words(row.sentence)}</span>
  </li>
);

export function ImageBuildsPanel({ page }: { page: ChildPage | null }) {
  if (page?.kind !== 'view' || page.view.imageBuilds === null) return null;
  const { heading, rows } = page.view.imageBuilds;
  return (
    <section aria-label={heading}>
      <h2>{heading}</h2>
      <ul data-image-build="">
        {rows.map((row) => (
          <ImageBuild key={row.id} row={row} />
        ))}
      </ul>
    </section>
  );
}

function Body({ body }: { body: LogBody }) {
  if ('text' in body) return <p>{body.kind === 'none' ? body.text : <span class={body.kind}>{body.text}</span>}</p>;
  const address = body.address;
  return body.kind === 'raw' ? (
    <pre data-log={address} aria-label={body.label} tabIndex={0}></pre>
  ) : (
    <ol data-readable={address} aria-label={body.label} tabIndex={0}></ol>
  );
}

const Anchor = ({ link, class: className }: { link: Link; class?: string }) => (
  <a href={link.href} class={className}>
    {link.text}
  </a>
);

export function ChildLogsPanel({ page }: { page: ChildPage | null }) {
  if (page?.kind !== 'view') return null;
  const { label, tabsLabel, tabs, toggle, body } = page.view.logs;
  return (
    <section aria-label={label} data-part="open-child">
      <div class="tabs">
        <ul aria-label={tabsLabel}>
          {tabs.map((tab) => (
            <li key={tab.text}>
              <a href={tab.href} aria-current={tab.current ? 'page' : undefined}>
                {tab.text}
              </a>
            </li>
          ))}
        </ul>
        {toggle !== null && <Anchor link={toggle} class="view" />}
      </div>
      <Body body={body} />
    </section>
  );
}
