// The Projects page's meaning: the facts Live leaves out (`GET /api/v0/projects`), and every word
// the page says of a Project, as plain values for the Presentation to draw. The fixture
// tests/fixtures/dashboard-api/projects.json is written by the Rust tests from the same structs.

import type { PauseAction, ProjectRequestKind } from './actions.ts';
import { array, decodeWith, nullable, object, record, string, type Decoded } from './decode.ts';
import { paletteSlot } from './events-page.ts';
import type { Hold, Live, LiveProject } from './live.ts';
import { parseQuery, type PageQuery } from './query.ts';
import { isPlain, type Link } from './sentences.ts';
import { cardMoment, type Moment } from './times.ts';

const holdMore = object({ reason: nullable(string), written: nullable(string), stampedAt: nullable(string) });
export type HoldMore = Decoded<typeof holdMore>;

const projectMore = object({
  name: string,
  // Entry for entry with the same Project's `held` and `externalBlockers` in the Live view.
  held: array(holdMore),
  blockerErrors: array(nullable(string)),
  // Each time is the status file's own text, given only where the Live view's time is null because it does not parse.
  pauseEnds: nullable(string),
  nextTrial: nullable(string),
  lastSweepEnded: nullable(string),
  demandAsked: record(nullable(string)),
});
export type ProjectMore = Decoded<typeof projectMore>;

// Why a status file that is there could not be read: its `text` is given only when it was read but is not JSON.
const unread = object({ why: string, text: nullable(string) });
export type Unread = Decoded<typeof unread>;

const projects = object({ projects: array(projectMore), unread: nullable(unread) });
export type Projects = Decoded<typeof projects>;

export const decodeProjects = (json: unknown): Projects => decodeWith(projects, json);

export type Tone = 'muted' | 'warning' | 'failure';

/** The first condition that holds names the Project's state. */
export function stateWord(project: LiveProject): { word: string; tone: Tone } {
  const running = project.running ?? 0;
  const hasDemand = Object.values(project.demand).some((demand) => (demand.count ?? 0) > 0);
  if (project.enabled === false) return { word: 'disabled', tone: 'muted' };
  if (project.asleep) return { word: 'asleep', tone: 'muted' };
  if (project.pause !== null) return { word: 'Paused', tone: 'warning' };
  if (project.held.length > 0) return { word: 'Held', tone: 'warning' };
  if (project.backingOff !== null) return { word: 'Backing off', tone: 'failure' };
  if (project.probeFailed) return { word: 'probe failing', tone: 'failure' };
  if (running > 0) return { word: `running ${running}`, tone: 'muted' };
  if (hasDemand) return { word: 'has Demand', tone: 'muted' };
  return { word: 'idle', tone: 'muted' };
}

/** A part of a fact: words, a time with the exact time behind it, or a value that is code. */
export type Part = string | { moment: Moment } | { code: string; title: string };
/** One sentence of a card; a fact is left out unless it holds. */
export type Fact = Part[];

const NO_MORE: HoldMore = { reason: null, written: null, stampedAt: null };

/** A time as the Live view's seconds, else as the status file wrote it when that did not parse; null when neither has it. */
const timeOf = (seconds: number | null, written: string | null | undefined, now: number, zone: string | undefined): Part | null =>
  seconds !== null ? { moment: cardMoment(seconds, now, zone) } : (written ?? null);

/** One Held cause as a sentence. Only the causes this Dashboard knows are spelled out; any other shows by its name alone. */
function heldCause(hold: Hold, more: HoldMore, now: number, zone: string | undefined): Fact {
  switch (hold.cause) {
    case 'credentials': {
      const need = hold.need.map((alternative) => alternative.join(' + ')).join(' or ');
      const files = hold.files.map((file) => `; ${file.path} ${file.problem}${file.line === null ? '' : ` at line ${file.line}`}`);
      return [`Held for credentials: needs ${need}${files.join('')}.`];
    }
    case 'foreign-claim': {
      const issues = hold.issues.map((claimed) => (claimed.issue === null ? claimed.kind : `${claimed.kind} ${claimed.issue}`));
      const history = hold.history === null ? '' : ` (${hold.history})`;
      // Null in both: the cause carried no stamp.
      const stampedAt = timeOf(hold.stampedAt, more.stampedAt, now, zone);
      const stamped = stampedAt === null ? [] : [', stamped ', stampedAt];
      return [`Held for a Foreign claim on ${issues.join(', ')}${history}`, ...stamped, '.'];
    }
    case 'box':
      return ['Held until its Box is built.'];
    case 'runtime':
      return [more.reason === null ? 'Held for its Runtime.' : `Held for its Runtime: ${more.reason.replace(/\.$/, '')}.`];
    case 'model-account':
      return ['Held while its Model account waits out a limit.'];
    // `written` is the cause as the status file wrote it; the Live view's name keeps only one bare word.
    case 'unknown':
      return [more.written ?? hold.name ?? 'unknown cause'];
  }
}

/** The facts a card lists, in the order the page has always listed them. */
export function cardFacts(project: LiveProject, more: ProjectMore | undefined, now: number, zone?: string): Fact[] {
  // A time the status file wrote in a form that is not a timestamp reaches the Live view as null; the Projects answer then has it as written.
  const when = (seconds: number | null, written: string | null | undefined): Part => timeOf(seconds, written, now, zone) ?? 'an unknown time';
  const facts: Fact[] = project.held.map((hold, at) => heldCause(hold, more?.held[at] ?? NO_MORE, now, zone));
  if (project.pause !== null) facts.push(['Paused until ', when(project.pause.ends, more?.pauseEnds)]);
  if (project.backingOff !== null) {
    const { failures, nextTrial } = project.backingOff;
    const trial = timeOf(nextTrial, more?.nextTrial, now, zone);
    const next: Fact = trial === null ? ['a Trial Child is running'] : ['next Trial Child ', trial];
    facts.push([`Backing off after ${failures} failure${failures === 1 ? '' : 's'}; `, ...next]);
  }
  if (project.probeFailed || project.probeIntervalSeconds !== null) {
    const interval = project.probeIntervalSeconds === null ? '' : `, every ${project.probeIntervalSeconds}s`;
    facts.push([`probe ${project.probeFailed ? 'failing' : 'ok'}${interval}`]);
  }
  const sweep = project.sweepFailing ? 'failing' : 'ok';
  if (project.lastSweep !== null) {
    facts.push([`sweep ${sweep}; last ended `, when(project.lastSweep.ended, more?.lastSweepEnded), `, ${project.lastSweep.succeeded ? 'succeeded' : 'failed'}`]);
  } else if (project.sweepFailing) {
    facts.push(['sweep failing; none ended yet']);
  }
  for (const [kind, demand] of Object.entries(project.demand)) {
    const count = demand.failed ? 'failed' : demand.count === null ? 'unknown' : String(demand.count);
    facts.push([`Demand ${kind}: ${count}, asked `, when(demand.asked, more?.demandAsked[kind])]);
  }
  const running = project.running ?? 0;
  if (project.weight !== null) {
    const cap = project.cap === null ? ', no Cap' : ` of Cap ${project.cap}`;
    facts.push([`running ${running}${cap} · Weight ${project.weight}`]);
  } else if (running > 0) {
    facts.push([`running ${running}`]);
  }
  project.externalBlockers.forEach((blocker, at) => {
    const error = more?.blockerErrors[at] ?? null;
    const owner = blocker.project === null ? '' : ` (${blocker.project})`;
    facts.push([`${blocker.issue} blocked by ${blocker.blocker}${owner}, ${blocker.state}${error === null ? '' : `: ${error}`}`]);
  });
  if (project.heldOnRoute > 0) facts.push([`${project.heldOnRoute} held on route`]);
  for (const child of project.olderBuildChildren) {
    facts.push([`Child ${child.child ?? 0} runs an older build: ${child.build}`]);
  }
  const build: Part[] = [];
  // Characters, not UTF-16 units: a cut inside a surrogate pair would be half a character.
  if (project.pin !== null) build.push('Pin ', { code: [...project.pin].slice(0, 12).join(''), title: project.pin });
  if (project.spindriftVersion !== null) build.push(`${project.pin === null ? '' : ' · '}spindrift ${project.spindriftVersion}`);
  if (build.length > 0) facts.push(build);
  return facts;
}

export type Span = { start: string; end: string; days: string[] | null };

const capitalised = (word: string): string => (word === '' ? '' : word[0]?.toUpperCase() + word.slice(1));

/** `on Mon, Tue and Fri from 09:00 to 17:30`, `every day from 22:00 to 06:00 the next day`. */
export function spanPhrase(span: Span): string {
  const days = span.days === null ? 'every day' : span.days.length === 0 ? 'on no day' : `on ${listDays(span.days.map(capitalised))}`;
  // `HH:MM` compares as text; the Configuration flake's options refuse any other form.
  const times =
    span.end < span.start ? `from ${span.start} to ${span.end} the next day`
    : span.end === span.start ? `for 24 hours from ${span.start}`
    : `from ${span.start} to ${span.end}`;
  return `${days} ${times}`;
}

const listDays = (days: string[]): string =>
  days.length > 1 ? `${days.slice(0, -1).join(', ')} and ${days[days.length - 1]}` : days.join('');

/** The Copy button's word, and what it says for a while once the flake text is on the clipboard. */
export const COPY = { idle: 'Copy', done: 'Copied', doneForMs: 1500 } as const;

/** A sentence and the flake text that sets what it says. */
export type Settings = { sentence: string; snippet: string };

const SET_IN_FLAKE = 'set in your Configuration flake, so change';

/** The Pool's sentence and flake text. */
export function poolSettings(size: number): Settings {
  const slots = size === 1 ? '1 Slot' : `${size} Slots`;
  return {
    sentence: `The Pool is ${slots}, shared by every Project. It is ${SET_IN_FLAKE} it there and Apply.`,
    snippet: `pool.size = ${size};`,
  };
}

/** A Project's sentence and flake text; none while the status file does not say whether it is enabled. */
export function projectSettings(project: LiveProject): Settings | null {
  if (project.enabled === null) return null;
  if (!project.enabled) {
    return {
      sentence: `${project.name} is turned off: Katabatic does not evaluate, build or check it. It is ${SET_IN_FLAKE} it there and Apply.`,
      snippet: `${attrPath(project.name)}.enabled = false;`,
    };
  }
  const sentences = [
    `${project.name} is enabled.`,
    project.cap === null ? 'It may run as many Children as the Pool allows.'
    : project.cap === 1 ? 'It may run up to 1 Child at once.'
    : `It may run up to ${project.cap} Children at once.`,
  ];
  if (project.weight !== null) sentences.push(`It has Weight ${project.weight} when Projects compete for Slots.`);
  const window = project.awakeWindow;
  if (window !== null) {
    sentences.push(
      window.length === 0
        ? 'It has no Awake window of its own, so it is awake whenever the host is.'
        : `It is awake only ${window.map(spanPhrase).join(', and ')}, inside the host's Awake window.`,
    );
  }
  const lines = [`${attrPath(project.name)} = {`, '  enabled = true;'];
  if (project.weight !== null) lines.push(`  weight = ${project.weight};`);
  lines.push(project.cap === null ? '  cap = null;' : `  cap = ${project.cap};`);
  if (window !== null) {
    if (window.length === 0) lines.push('  awakeWindow = [ ];');
    else lines.push('  awakeWindow = [', ...window.map((one) => `    ${spanAttrs(one)}`), '  ];');
  }
  lines.push('};');
  return { sentence: `${sentences.join(' ')} These are ${SET_IN_FLAKE} them there and Apply.`, snippet: lines.join('\n') };
}

/** `days` is left out when null: the option's default is every day. */
function spanAttrs(span: Span): string {
  const days = span.days === null ? '' : ` days = [ ${span.days.map(nixString).join(' ')} ];`;
  return `{ start = ${nixString(span.start)}; end = ${nixString(span.end)};${days} }`;
}

const NIX_KEYWORDS = ['assert', 'else', 'if', 'in', 'inherit', 'let', 'or', 'rec', 'then', 'with'];

/** `projects.demo`, or `projects."my.proj"` when the name is not a plain Nix identifier. */
export function attrPath(name: string): string {
  const plain = /^[A-Za-z_][A-Za-z0-9_'-]*$/.test(name) && !NIX_KEYWORDS.includes(name);
  return `projects.${plain ? name : nixString(name)}`;
}

/** A Nix string literal; `${` would open an interpolation, so it is escaped along with `\` and `"`. */
function nixString(text: string): string {
  const escaped = text
    .replace(/[\\"]/g, (c) => `\\${c}`)
    .replace(/\$\{/g, '\\${')
    .replace(/\n/g, '\\n')
    .replace(/\r/g, '\\r')
    .replace(/\t/g, '\\t');
  return `"${escaped}"`;
}

export type ProjectCard = {
  /** The anchor `/projects#name` reaches; none for a name a link cannot carry. */
  id: string | null;
  name: string;
  state: { word: string; tone: Tone };
  /** The Project's palette slot, as the Ledger's line for it shows. */
  colour: number;
  /** The Requests the card offers, in order. */
  requests: ProjectRequestKind[];
  /** What pausing offers: resume while Paused, else pause; none for a disabled Project, which both refuse. */
  pause: PauseAction | null;
  /** None for a disabled Project, which lists nothing of what else it holds. */
  facts: Fact[];
  settings: Settings | null;
  /** The Project's History and Events, keeping only the settings; none for a name a link cannot carry. */
  links: { history: Link; events: Link } | null;
};

export type ProjectsView =
  | { kind: 'cards'; heading: string; pool: Settings; cards: ProjectCard[] }
  /** In place of the cards, when the status file gives none; `raw` is the file's text, to show beneath the message. */
  | { kind: 'no-status'; heading: string; message: string; raw: string | null };

const HEADING = 'Projects';

/** What the page says with no word of why, which is all the Live view gives; the Projects answer may give the why. */
export const NO_STATUS = {
  missing: 'No status file in this State root; Katabatic may not have run yet.',
  unreadable: 'The status file cannot be read.',
  'not-json': 'The status file is not valid JSON, so it is not interpreted.',
} as const;

/** The words the server-rendered page has for a status file that is there but cannot be read, from its why. */
function noStatus(word: 'unreadable' | 'not-json', unread: Unread | null): { message: string; raw: string | null } {
  if (unread === null) return { message: NO_STATUS[word], raw: null };
  if (unread.text === null) return { message: `The status file cannot be read: ${unread.why}`, raw: null };
  return { message: `The status file is shown raw, not interpreted. ${unread.why}`, raw: unread.text };
}

/** What the page says, from the Live view and the facts it leaves out, `now` in epoch seconds. */
export function projectsView(live: Live, more: Projects, query: PageQuery, now: number, zone?: string): ProjectsView {
  if ('unreadable' in live.status) {
    const word = live.status.unreadable;
    if (word === 'missing') return { kind: 'no-status', heading: HEADING, message: NO_STATUS.missing, raw: null };
    return { kind: 'no-status', heading: HEADING, ...noStatus(word, more.unread) };
  }
  const settings = parseQuery(query.settings());
  const cards = live.projects.map((project, at): ProjectCard => {
    // The two answers may be a poll apart: the same position when it names the Project, else by name.
    const extra = [more.projects[at], ...more.projects].find((candidate) => candidate?.name === project.name);
    const plain = isPlain(project.name);
    const filter = settings.with('project', project.name);
    return {
      id: plain ? project.name : null,
      name: project.name,
      state: stateWord(project),
      colour: paletteSlot(project.name),
      // Backing off is the fact, not the state word: a Held Project may be backing off too, and can be tried again.
      requests: project.backingOff === null ? ['check-now'] : ['check-now', 'try-again'],
      pause: project.enabled === false ? null : project.pause !== null ? 'resume' : 'pause',
      facts: project.enabled === false ? [] : cardFacts(project, extra, now, zone),
      settings: projectSettings(project),
      links: plain
        ? { history: { text: 'History', href: `/${filter}` }, events: { text: 'Events', href: `/events${filter}` } }
        : null,
    };
  });
  return { kind: 'cards', heading: HEADING, pool: poolSettings(live.pool?.size ?? 0), cards };
}
