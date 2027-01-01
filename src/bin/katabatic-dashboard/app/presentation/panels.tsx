// Panels registered by name, and each page's layout: a list of those names. Rearranging a page is a change to its list.

import type { ComponentChild } from 'preact';
import type { PageHeader, Theme } from '../meaning/chrome.ts';
import type { ChildPage, Feed, LedgerPage, ProjectsPage } from '../view.ts';
import { ChildFactsPanel, ChildLogsPanel, ImageBuildsPanel } from './child.tsx';
import { EventsPanel } from './events.tsx';
import { Header } from './header.tsx';
import { HistoryPanel } from './history.tsx';
import { HeadlinePanel, ProjectLinesPanel, RunningPanel, SlotsPanel, UsagePanel } from './ledger.tsx';
import { Progress } from './progress.tsx';
import { PrototypeSwitcher } from './prototype-peek-fold.tsx';
import { PoolPanel, ProjectsPanel, type RequestsView } from './projects.tsx';

/** Every plain value a page can offer its panels; a panel takes the ones it draws and never fetches. */
export type PageValues = {
  /** The page's one top-level heading, which is not drawn but is read out, and takes the focus on a move. */
  heading: string;
  /** Whether that heading is drawn, as a Child's is: its heading is the one line that says which Child this is. */
  headingShown?: boolean;
  /** Whether what is drawn is what the server last said; the page's main is marked when it is not. */
  current: boolean;
  header: PageHeader;
  notice: string | null;
  updated: boolean;
  onLook: (look: string) => void;
  onTheme: (theme: Theme) => void;
  feed: Feed;
  projects: ProjectsPage | null;
  child: ChildPage | null;
  ledger: LedgerPage | null;
  /** Asks for the next older page of History or Events, whichever is on show; stable, as the marker that holds it is set up once per load. */
  onOlder: () => void;
  /** Only when the Dashboard offers actions and the page carries its token; `null` offers none. */
  requests: RequestsView | null;
  /** Whether the bar for a wait on a page is drawn. */
  waiting: boolean;
};

/** `chrome` panels sit outside the page's main, above it if listed before its content and below it if after. */
type Panel = { place: 'chrome' | 'main'; draw: (values: PageValues) => ComponentChild };

export const panels = {
  header: {
    place: 'chrome',
    draw: (v) => <Header header={v.header} notice={v.notice} updated={v.updated} onLook={v.onLook} onTheme={v.onTheme} />,
  },
  events: { place: 'main', draw: (v) => <EventsPanel feed={v.feed} onOlder={v.onOlder} /> },
  pool: { place: 'main', draw: (v) => <PoolPanel page={v.projects} /> },
  projects: { place: 'main', draw: (v) => <ProjectsPanel page={v.projects} requests={v.requests} /> },
  child: { place: 'main', draw: (v) => <ChildFactsPanel page={v.child} /> },
  imageBuilds: { place: 'main', draw: (v) => <ImageBuildsPanel page={v.child} /> },
  childLogs: { place: 'main', draw: (v) => <ChildLogsPanel page={v.child} /> },
  headline: { place: 'main', draw: (v) => <HeadlinePanel page={v.ledger} /> },
  slots: { place: 'main', draw: (v) => <SlotsPanel page={v.ledger} /> },
  projectLines: { place: 'main', draw: (v) => <ProjectLinesPanel page={v.ledger} /> },
  last24: { place: 'main', draw: (v) => <UsagePanel page={v.ledger} /> },
  running: { place: 'main', draw: (v) => <RunningPanel page={v.ledger} requests={v.requests} /> },
  history: { place: 'main', draw: (v) => <HistoryPanel page={v.ledger} onOlder={v.onOlder} /> },
  progress: { place: 'chrome', draw: (v) => <Progress on={v.waiting} /> },
  protoSwitcher: { place: 'chrome', draw: () => <PrototypeSwitcher /> },
} satisfies Record<string, Panel>;

export type PanelName = keyof typeof panels;

export const ledgerLayout: PanelName[] = ['header', 'headline', 'slots', 'projectLines', 'last24', 'running', 'history', 'progress', 'protoSwitcher'];
export const eventsLayout: PanelName[] = ['header', 'events', 'progress'];
export const projectsLayout: PanelName[] = ['header', 'pool', 'projects', 'progress'];
export const childLayout: PanelName[] = ['header', 'child', 'imageBuilds', 'childLogs', 'progress'];

/** The panels of `layout`, in its order, with the main made of those that are content. */
export function Layout({ layout, values }: { layout: PanelName[]; values: PageValues }) {
  const entries = layout.map((name) => panels[name] as Panel);
  const first = entries.findIndex((entry) => entry.place === 'main');
  const last = entries.map((entry) => entry.place).lastIndexOf('main');
  return (
    <>
      {entries.slice(0, first === -1 ? entries.length : first).map((entry) => entry.draw(values))}
      {first !== -1 && (
        <main data-current={values.current ? undefined : 'false'}>
          <h1 class={values.headingShown === true ? undefined : 'visually-hidden'} tabIndex={-1}>
            {values.heading}
          </h1>
          {entries.slice(first, last + 1).map((entry) => entry.draw(values))}
        </main>
      )}
      {first !== -1 && entries.slice(last + 1).map((entry) => entry.draw(values))}
    </>
  );
}
