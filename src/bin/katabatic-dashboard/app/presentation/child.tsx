// The Child page's panels: the Child's facts, the Box image's events, and the open Child's logs.
// Each draws what the meaning layer says of the Child; only the open log reaches out, to follow its file
// (data/log.ts says what to ask and what each answer adds), into the element the meaning leaves empty.

import { Fragment, type ComponentChild } from 'preact';
import { useEffect, useRef } from 'preact/hooks';
import { createLogFollower, FOLLOW_MS, following, realLogFetch, type LogChange, type LogView } from '../data/log.ts';
import { LOG_UNREADABLE, type ChildFact, type ChildLogs, type ImageBuildRow, type LogBody } from '../meaning/child.ts';
import type { Link, Phrase } from '../meaning/sentences.ts';
import type { ChildPage } from '../view.ts';
import { ExternalLink } from './links.tsx';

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
      return <dd>{fact.href === null ? fact.text : <ExternalLink href={fact.href} text={fact.text} />}</dd>;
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

const atBottom = (el: HTMLElement): boolean => el.scrollTop + el.clientHeight >= el.scrollHeight - 2;

function show(el: HTMLElement, change: LogChange): void {
  const bottom = atBottom(el);
  if (change.kind === 'unreadable') {
    // In the place of the text: a row of its own in the readable list.
    if (el instanceof HTMLOListElement) el.replaceChildren(Object.assign(document.createElement('li'), { textContent: LOG_UNREADABLE }));
    else el.textContent = LOG_UNREADABLE;
    return;
  }
  // The server escapes the rows, so its markup is parsed inertly, in a template, and only then moved in.
  const rows = document.createElement('template');
  if (el instanceof HTMLOListElement) rows.innerHTML = change.content;
  const add = el instanceof HTMLOListElement ? rows.content : change.content;
  if (change.kind === 'replace') el.replaceChildren(add);
  else el.append(add);
  if (change.kind === 'replace' || bottom) el.scrollTop = el.scrollHeight;
}

/** Fills the open log, and keeps it following the file while it stays on show; another log is another follower. */
function useFollowing(address: string, view: LogView) {
  const element = useRef<HTMLPreElement & HTMLOListElement>(null);
  useEffect(() => {
    const follower = createLogFollower(address, view, realLogFetch);
    const follow = (): void => {
      const el = element.current;
      if (el === null || !following(location.search, document.visibilityState === 'visible')) return;
      void follower.step().then((change) => change !== null && element.current === el && show(el, change));
    };
    follow();
    const timer = setInterval(follow, FOLLOW_MS);
    return () => {
      clearInterval(timer);
      follower.stop();
    };
  }, [address, view]);
  return element;
}

function OpenLog({ view, address, label }: { view: LogView; address: string; label: string }) {
  const element = useFollowing(address, view);
  // Keyed by the log, so another one is another element, empty until its own text comes.
  return view === 'raw' ? (
    <pre key={address} ref={element} data-log={address} aria-label={label} tabIndex={0}></pre>
  ) : (
    <ol key={address} ref={element} data-readable={address} aria-label={label} tabIndex={0}></ol>
  );
}

function Body({ body }: { body: LogBody }) {
  if ('text' in body) return <p>{body.kind === 'none' ? body.text : <span class={body.kind}>{body.text}</span>}</p>;
  return <OpenLog view={body.kind} address={body.address} label={body.label} />;
}

const Anchor = ({ link, class: className }: { link: Link; class?: string }) => (
  <a href={link.href} class={className}>
    {link.text}
  </a>
);

export const ChildLogsPanel = ({ page }: { page: ChildPage | null }) => (page?.kind === 'view' ? <LogsPanel logs={page.view.logs} /> : null);

/** The logs Panel of the open Child, wherever it sits: the Child's page, or the Ledger. */
export function LogsPanel({ logs }: { logs: ChildLogs }) {
  const { label, tabsLabel, tabs, toggle, body, close } = logs;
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
        {close !== null && <Anchor link={close} class="close" />}
      </div>
      <Body body={body} />
    </section>
  );
}
