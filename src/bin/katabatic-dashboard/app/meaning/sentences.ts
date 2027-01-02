// What the Events page says of each entry: a sentence for an event, and the line itself for one
// this build cannot read. Words only: a link is the identity it names, given as an app path.

import type { Entry, Origin, Refusal, RequestKind } from './events.ts';
import { clockParts } from './times.ts';

export type Link = { text: string; href: string };
export type Phrase = (string | Link)[];

/** `line` is a line shown as written, for an entry that is not drawn from its fields. */
export type Sentence = { words: Phrase; line: string | null };

export type Options = {
  /** An IANA time zone name; the browser's when absent. */
  zone?: string;
  /** Whether a Child's number links to its own page; off where the page is that Child's. */
  linkChild?: boolean;
};

// The drill-in route compares the id as received, so an id that would need percent-encoding
// cannot be linked.
export const isPlain = (segment: string): boolean => /^[A-Za-z0-9._~:-]+$/.test(segment);

/** An instant as `YYYY-MM-DD HH:MM` in `zone`, as the page words the time of a row. */
export function timeText(seconds: number, zone?: string): string {
  const p = clockParts(seconds, zone);
  return `${p.year}-${p.month}-${p.day} ${p.hour}:${p.minute}`;
}

const refusalWords: Record<Refusal, string> = {
  'no-such-project': 'no such Project',
  disabled: 'Project is disabled',
  asleep: 'Project is outside its Awake window',
  paused: 'Project is Paused',
  'rate-limited': 'Project is rate limited',
  stale: 'Request is too old',
  unreadable: 'Request file could not be read',
  'not-backing-off': 'Project is not Backing off',
  'no-such-child': 'no running Child',
};

/** Who made a Request or a Pause, as the tail of its sentence. */
const madeBy = (origin: Origin): string =>
  origin.via === 'dashboard' ? ', made on the Dashboard'
  : origin.user === '' ? ', made by the command line'
  : `, made by ${origin.user} at the command line`;

const requestWords = (kind: RequestKind, target: string): string =>
  kind === 'check-now' ? `Request to check ${target} now`
  : kind === 'try-again' ? `Request to try ${target} again`
  : `Request to abort Child ${target}`;

const SHOWN_RAW = 'Shown raw, not interpreted:';

/** A list in one line, or `none` when it is empty. */
const listed = (items: string[], separator: string): string => (items.length === 0 ? 'none' : items.join(separator));

export function sentence(entry: Entry, options: Options = {}): Sentence {
  const { zone, linkChild = true } = options;
  const child = (number: number, childId: string | undefined): Phrase => [
    'Child ',
    ...(linkChild && childId !== undefined && isPlain(childId)
      ? [{ text: String(number), href: `/child/${childId}` }]
      : [String(number)]),
  ];
  // What a Child's event names: its issue, or for a security Child its source, in the words the
  // sentence uses for it. Neither when an older event carried neither.
  const named = (work: { issue?: number; source?: string }): string | undefined =>
    work.issue !== undefined ? `#${work.issue}` : work.source;
  // A Child as the sentence's subject, with what it works on when the event says.
  const subject = (number: number, childId: string | undefined, work: { issue?: number; source?: string }): Phrase => [
    ...child(number, childId),
    ...(named(work) === undefined ? [] : [` (${named(work)})`]),
  ];
  const said = (...words: Phrase): Sentence => ({ words, line: null });
  switch (entry.kind) {
    case 'child-started':
      return said(...child(entry.child, entry.childId), ` started as a ${entry.childKind} Child`);
    case 'child-adopted':
      return said(
        ...subject(entry.child, entry.childId, entry),
        ' was taken up across the upgrade and given an identity',
      );
    case 'leftover-child-gone':
      return said(...subject(entry.child, entry.childId, entry), ' from an earlier Katabatic had already gone');
    case 'leftover-child-asked-to-stop':
      return said(...subject(entry.child, entry.childId, entry), ' from an earlier Katabatic was asked to stop');
    case 'leftover-child-ended':
      return said(...subject(entry.child, entry.childId, entry), ' from an earlier Katabatic ended');
    // That Child has no page of its own to link to.
    case 'child-not-started':
      return said(`Child ${entry.child} not started: ${entry.why}`);
    case 'child-claimed':
      return said(...child(entry.child, entry.childId), ` claimed ${named(entry) ?? 'work'}`);
    case 'image-build-started':
      return said(...child(entry.child, entry.childId), ' began building its Box image');
    case 'image-build-finished':
      return said(...child(entry.child, entry.childId), ' finished building its Box image');
    case 'box-started':
      return said(
        ...subject(entry.child, entry.childId, entry),
        entry.phase === undefined ? ' started a Box' : ` started a ${entry.phase} Box`,
      );
    case 'waiting-out-a-limit':
      return said(
        ...subject(entry.child, entry.childId, entry),
        ' is waiting out a limit',
        ...(entry.reset === undefined ? [] : [`, reset ${timeText(entry.reset, zone)}`]),
      );
    case 'waiting-out-a-limit-ended':
      return said(...subject(entry.child, entry.childId, entry), ' stopped waiting out a limit');
    // The API gives a pull request or run by its number, not a URL, so neither is a link.
    case 'waiting-on-ci':
      return said(
        ...subject(entry.child, entry.childId, entry),
        entry.run === undefined
          ? ` began waiting on CI for its PR #${entry.pr}`
          : ` is waiting on CI run ${entry.run} for its PR #${entry.pr}`,
      );
    case 'recover-outcome':
      return said(`A recover Child settled #${entry.issue}: ${entry.outcome}`);
    case 'child-ended': {
      const ended = entry.outcome ?? entry.reason ?? entry.exit;
      const after = [entry.recover, entry.note, entry.pr === undefined ? undefined : `pull request #${entry.pr}`]
        .filter((part) => part !== undefined)
        .map((part) => ` · ${part}`);
      return said(
        ...subject(entry.child, entry.childId, entry),
        ` ended: ${ended}${entry.code ? ` (exit ${entry.code})` : ''}${after.join('')}`,
      );
    }
    case 'report-line-undecodable':
      return said(...child(entry.child, entry.childId), ' wrote a report line that could not be decoded');
    case 'turn-expired':
      return said(...child(entry.child, entry.childId), "'s turn expired");
    case 'pr-merged': {
      const pr = entry.pr === undefined ? '' : ` · PR #${entry.pr}`;
      return entry.child === undefined
        ? said(`Pull request for #${entry.issue} merged late${pr}`)
        : said(...child(entry.child, entry.childId), `'s pull request for #${entry.issue} merged${pr}`);
    }
    case 'held': {
      const detail =
        entry.cause === 'credentials' ? `credentials: needs ${listed(entry.need.map((names) => names.join(' + ')), ' or ')}`
        : entry.cause === 'foreign-claim' ? `foreign-claim: ${listed(entry.issues.map((c) => `#${c.issue} (${c.kind})`), ', ')}`
        : entry.cause === 'unknown' ? (entry.name ?? 'unknown cause')
        : entry.cause;
      return said(`Project Held: ${detail}`);
    }
    case 'hold-ended': {
      const detail =
        entry.cause === 'foreign-claim' ? `foreign-claim: ${listed(entry.issues.map((c) => `#${c.issue}`), ', ')}`
        : entry.cause === 'unknown' ? (entry.name ?? 'unknown cause')
        : entry.cause;
      return said(`Project hold ended: ${detail}`);
    }
    case 'box-built':
      return said(`Box build ${entry.result}`);
    case 'foreign-claims-changed':
      return said(`Foreign claims changed: ${listed(entry.issues.map((c) => `#${c.issue}`), ', ')}`);
    case 'external-blockers-changed':
      return said(
        `External blockers changed: ${listed(entry.issues.map((b) => `#${b.issue} waits on ${b.blocker}`), ', ')}`,
      );
    case 'pool-resized':
      return said(`Pool resized from ${entry.from} to ${entry.to}`);
    case 'model-account-limited':
      return said(`Model account ${entry.account ?? '(host)'} limited`);
    case 'model-account-released':
      return said(`Model account ${entry.account ?? '(host)'} released`);
    case 'project-asleep':
      return said('Project outside its Awake window, so it starts nothing');
    case 'project-awake':
      return said('Project inside its Awake window again');
    case 'backing-off':
      return said('Project started Backing off');
    case 'backing-off-ended':
      return said('Project stopped Backing off');
    case 'trial-brought-forward':
      return said('Backing-off wait ended early at a Request, so the Trial Child may start now');
    case 'paused':
      return said(
        `Project paused until ${timeText(entry.ends, zone)}${entry.origin === undefined ? '' : madeBy(entry.origin)}`,
      );
    case 'resumed':
      return said('Project resumed before its pause ended');
    case 'pause-expired':
      return said(`Project's pause ended at ${timeText(entry.ends, zone)}`);
    case 'demand-changed':
      return said(`Demand changed: work ${entry.work}, research ${entry.research}, recover ${entry.recover}`);
    case 'probe-failed':
      return said(`Asking for Demand failed: ${entry.cause}`);
    case 'probe-rate-limited':
      return said(
        `Asking for Demand was rate limited${entry.reset === undefined ? '' : `, reset ${timeText(entry.reset, zone)}`}`,
      );
    case 'probe-recovered':
      return said('Asking for Demand worked again');
    case 'sweep-failed':
      return said('Late-merge sweep failed');
    case 'sweep-recovered':
      return said('Late-merge sweep recovered');
    case 'late-merge-recorded':
      return said(`Late merge recorded for #${entry.issue}`);
    case 'request-accepted':
      return said(`${requestWords(entry.requestKind, entry.target)} accepted${madeBy(entry.origin)}`);
    case 'request-refused': {
      // An unreadable Request's file gave no kind or target, so it is named by its id.
      const request =
        entry.requestKind !== undefined ? requestWords(entry.requestKind, entry.target ?? 'unknown')
        : entry.target !== undefined ? `Request for ${entry.target}`
        : `Request ${entry.request}`;
      const by = entry.origin === undefined ? '' : madeBy(entry.origin);
      return said(`${request} refused${by}: ${refusalWords[entry.reason]}`);
    }
    case 'stopping':
      return said('Katabatic is stopping');
    case 'began-waiting-to-replace-itself':
      return said(`Katabatic began waiting to be replaced by build ${entry.applied}`);
    case 'replacement-cancelled':
      return said(`Replacement by build ${entry.applied} cancelled`);
    case 'replacement-failed':
      return said(`Replacement by build ${entry.applied} failed`);
    case 'replaced':
      return said(`Replaced build ${entry.old} with ${entry.new}; ${entry.children} Children handed over`);
    case 'events-lost':
      return said(
        `${entry.count} events were lost from history between ${timeText(entry.from, zone)} and ${timeText(entry.to, zone)}`,
      );
    // A line that is not drawn from its fields is told by its name and shown as it was written.
    case 'unknown':
      return { words: [entry.event ?? '(no kind)'], line: entry.line };
    case 'unreadable':
      return { words: [`${entry.event ?? '(no kind)'}: its fields could not be read`], line: entry.line };
    case 'not-built-for':
      return { words: [`${SHOWN_RAW} it carries a marker this Dashboard was not built for.`], line: entry.line };
    case 'not-json':
      return {
        words: [`${SHOWN_RAW} it is not valid JSON (a write may have been cut short).`],
        line: entry.line,
      };
  }
}
