// The Child page's meaning: one Child's facts (`GET /api/v0/children/<id>`), and every word the
// page says of them, as plain values for the Presentation to draw. The fixtures
// tests/fixtures/dashboard-api/child.{running,ended,failed}.json are written by the Rust tests
// from the same structs.

import { array, boolean, decodeWith, literal, nullable, number, object, string, tagged, type Decoded } from './decode.ts';
import { decodeEntry, type Entry } from './events.ts';
import { paletteSlot } from './events-page.ts';
import { ledgerWithoutChild, type PageQuery } from './query.ts';
import { sentence, timeText, type Link, type Phrase } from './sentences.ts';
import { clockMoment, type Moment } from './times.ts';
import { ciHref, repositoryOf } from './tracker.ts';
import { compactDuration } from '../wording.ts';

// A word a newer build may have another of; `written` is given only when it is as plain as a cause's word.
export const word = tagged('case', { known: { word: string }, unknown: { written: nullable(string) } });
export type Word = Decoded<typeof word>;

const went = literal('succeeded', 'found-nothing', 'failed');
export type Went = Decoded<typeof went>;

export const result = object({ went, verdict: nullable(string), outcome: nullable(word), reason: nullable(word) });
export type ChildResult = Decoded<typeof result>;

const log = object({ address: string, state: literal('present', 'pruned', 'missing'), readable: boolean });
export type ChildLog = Decoded<typeof log>;

const child = object({
  id: string,
  project: string,
  number: number,
  kind: nullable(word),
  issue: nullable(number),
  source: nullable(string),
  slot: nullable(number),
  note: nullable(string),
  why: nullable(string),
  // Null when no start reads.
  started: nullable(number),
  ended: nullable(number),
  // Null while the Child runs.
  result: nullable(result),
  pr: nullable(number),
  ciWait: nullable(object({ pr: nullable(number), run: nullable(number) })),
  tracker: nullable(object({ name: string, scope: string })),
  imageBuilds: array(decodeEntry),
  logs: object({ child: nullable(log), passes: array(log) }),
});
export type Child = Decoded<typeof child>;

export const decodeChild = (json: unknown): Child => decodeWith(child, json);

export type Tone = 'success' | 'neutral' | 'failure';

/** What one line of the Child's facts says; `text` is what it reads as, whatever else the kind carries. */
export type ChildFact = { label: string; text: string } & (
  /** `href` is where the fact is on the Project's Tracker, when it has pages to link to. */
  | { kind: 'text'; href: string | null }
  | { kind: 'project'; colour: number }
  /** `tone` is none while the Child runs. */
  | { kind: 'outcome'; tone: Tone | null }
  /** `moment` is none for a time the Child has not (yet) got. */
  | { kind: 'time'; moment: Moment | null }
);

export type ChildView = {
  /** The page's title. */
  title: string;
  heading: string;
  colour: number;
  /** The label of the section the facts are in. */
  label: string;
  facts: ChildFact[];
  /** None when no line of it can be drawn, as no heading stands over an empty list. */
  imageBuilds: { heading: string; rows: ImageBuildRow[] } | null;
  logs: ChildLogs;
};

export type LogTab = { text: string; href: string; current: boolean };

/** What the selected log shows: a word when there is no text to read, else where its text is and how to show it. */
export type LogBody =
  | { kind: 'none' | 'pruned' | 'missing'; text: string }
  | { kind: 'raw' | 'readable'; label: string; address: string };

export type ChildLogs = {
  /** The labels of the region, and of the list of tabs in it. */
  label: string;
  tabsLabel: string;
  tabs: LogTab[];
  /** Offered for a Pass log that reads as rows: to show it as written, or back as rows. */
  toggle: Link | null;
  body: LogBody;
  /** Offered where the logs sit on a page that is not the Child's, to leave them. */
  close: Link | null;
};

/** What a present log says when its text could not be fetched, which only the page finds out. */
export const LOG_UNREADABLE = 'unreadable';

/** One of the Child's own events: when, and what the Events page says of it. */
export type ImageBuildRow = { id: string; time: Moment | null; sentence: Phrase };

export const TONES: Record<Went, Tone> = { succeeded: 'success', 'found-nothing': 'neutral', failed: 'failure' };

/** A word as the page says it; a newer build's word that is not plain is only known to have been written. */
export const wordText = (given: Word): string => (given.case === 'known' ? given.word : (given.written ?? 'unknown'));

/** The verdict, else the outcome, else the reason the Child gave. */
export function outcomeText(result: ChildResult): string {
  if (result.verdict !== null) return result.verdict;
  const given = result.outcome ?? result.reason;
  return given === null ? 'none recorded' : wordText(given);
}

const orNone = (value: string | number | null): string => (value === null ? 'none' : String(value));

/** A time as the page's lines have it, `YYYY-MM-DD HH:MM`, with the exact time behind it. */
const momentOf = (seconds: number, zone: string | undefined): Moment => ({ ...clockMoment(seconds, zone), text: timeText(seconds, zone) });

/** How long the Child ran, or has been running at `now`; a start ahead of now is as recent as one can be. */
function durationText(child: Child, now: number): string {
  if (child.result === null) return child.started === null ? 'still running' : `still running, ${compactDuration(Math.max(0, now - child.started))}`;
  return child.started === null || child.ended === null || child.ended < child.started ? 'unknown' : compactDuration(child.ended - child.started);
}

/** A line only while the Child waits on CI; the run is named when it is known, else its pull request. */
function ciText(wait: NonNullable<Child['ciWait']>): string {
  if (wait.run !== null) return `waiting on CI run ${wait.run}`;
  return wait.pr === null ? 'waiting on CI' : `waiting on CI for its PR #${wait.pr}`;
}

/** A line that is not an interpreted event draws no row; one only known by its name has no time to give. */
function imageBuildRow(entry: Entry, zone: string | undefined): ImageBuildRow | null {
  if (entry.kind === 'not-json' || entry.kind === 'not-built-for') return null;
  const time = entry.kind === 'unknown' || entry.kind === 'unreadable' ? null : momentOf(entry.at, zone);
  // The page is this Child's, so its number is not a link to itself.
  return { id: entry.id, time, sentence: sentence(entry, { zone, linkChild: false }).words };
}

/** The tab and log the query selects; a tab that is not plain digits, or names none of this Child's, is the Child log. */
function selectedTab(query: PageQuery, passes: number): number {
  const tab = query.get('tab');
  const at = tab !== null && /^[0-9]+$/.test(tab) ? Number(tab) : 0;
  return at <= passes ? at : 0;
}

/** `page` is the path the links are built on, with the query as the page has it. */
function logsView(child: Child, query: PageQuery, page: string, close: Link | null): ChildLogs {
  const selected = selectedTab(query, child.logs.passes.length);
  const labels = [child.logs.child === null ? 'Child log (none)' : 'Child log', ...child.logs.passes.map((_, at) => `Pass log ${at + 1}`)];
  const tabs = labels.map((text, at) => ({ text, href: `${page}${query.with('tab', String(at))}`, current: at === selected }));
  const log = selected === 0 ? child.logs.child : (child.logs.passes[selected - 1] ?? null);
  const raw = query.get('log') === 'raw';
  let body: LogBody;
  let toggle: Link | null = null;
  if (log === null) body = { kind: 'none', text: 'none' };
  else if (log.state !== 'present') body = { kind: log.state, text: log.state };
  else {
    if (log.readable) toggle = raw ? { text: 'readable', href: `${page}${query.with('log', null)}` } : { text: 'as written', href: `${page}${query.with('log', 'raw')}` };
    body = log.readable && !raw ? { kind: 'readable', label: 'Readable log', address: log.address } : { kind: 'raw', label: 'Raw log', address: log.address };
  }
  return { label: 'Open Child', tabsLabel: 'Logs', tabs, toggle, body, close };
}

/** The logs of the Child open on the Ledger: its links stay on the Ledger, keeping `open`, and Close drops `open` and `tab`. */
export const ledgerLogsView = (child: Child, query: PageQuery): ChildLogs =>
  logsView(child, query, '/', { text: 'Close', href: ledgerWithoutChild(query) });

/** What the page says of the Child, `now` in epoch seconds. */
export function childView(child: Child, query: PageQuery, now: number, zone?: string): ChildView {
  const started = child.started === null ? null : momentOf(child.started, zone);
  const ended = child.ended === null ? null : momentOf(child.ended, zone);
  const repository = repositoryOf(child.tracker);
  const text = (label: string, value: string | number | null, href: string | null = null): ChildFact => ({ label, kind: 'text', text: orNone(value), href });
  const colour = paletteSlot(child.project);
  const facts: ChildFact[] = [
    { label: 'Project', kind: 'project', text: child.project, colour },
    text('Kind', child.kind === null ? null : wordText(child.kind)),
    text('Issue', child.issue, repository === null || child.issue === null ? null : `${repository}/issues/${child.issue}`),
    ...(child.source === null ? [] : [text('Source', child.source)]),
    text('Slot', child.slot),
    child.result === null
      ? { label: 'Outcome', kind: 'outcome', text: 'none yet: this Child is still running', tone: null }
      : { label: 'Outcome', kind: 'outcome', text: outcomeText(child.result), tone: TONES[child.result.went] },
    text('Note', child.note),
    text('Why', child.why),
    { label: 'Started', kind: 'time', text: started?.text ?? 'unknown', moment: started },
    { label: 'Ended', kind: 'time', text: ended?.text ?? 'unknown', moment: ended },
    text('Duration', durationText(child, now)),
    ...(child.ciWait === null ? [] : [text('CI', ciText(child.ciWait), ciHref(repository, child.ciWait))]),
    text('Pull request', child.pr === null ? null : `#${child.pr}`, repository === null || child.pr === null ? null : `${repository}/pull/${child.pr}`),
  ];
  const title = `Child ${child.number} of ${child.project}`;
  const rows = child.imageBuilds.flatMap((entry) => imageBuildRow(entry, zone) ?? []);
  const imageBuilds = rows.length === 0 ? null : { heading: 'Box image', rows };
  return { title, heading: `${title}, started ${started?.iso ?? 'unknown'}`, colour, label: 'Child', facts, imageBuilds, logs: logsView(child, query, `/child/${child.id}`, null) };
}
