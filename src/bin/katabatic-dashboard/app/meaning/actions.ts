// The Projects page's actions in words: the controls' names, the pause length's input, and the
// mark each action shows while it is pending and after. Every mark's text is written to be heard
// alone, because the Presentation puts it in a live region.

import { decodeWith, literal, nullable, number, object, oneOf, string, type Decoded } from './decode.ts';
import { livePause } from './live.ts';
import type { Tone } from './projects.ts';

/** The accessible names of the controls, as the page named them before the app drew it. */
export const CONTROLS = {
  checkNow: 'Check for work now',
  tryAgain: 'Try again now',
  pause: 'Pause',
  resume: 'Resume',
} as const;

/** The pause length's text input; the length is `katabatic pause`'s, as `parse_length` reads it. */
export const PAUSE_LENGTH = {
  label: 'Pause for',
  hint: 'A whole number of s, m, h or d, like 2h or 30m. Leave it empty for the longest pause the description allows.',
  example: '2h',
} as const;

/** The Requests that name a Project. */
export type ProjectRequestKind = 'check-now' | 'try-again';
/** Every Request the page asks: abort names a Child by its id, the others a Project by its name. */
export type RequestKind = ProjectRequestKind | 'abort';

/** How far a Request has got; `failed` is a POST that wrote nothing. `reason` is the word Katabatic refused with, any word it may use. */
export type RequestStage =
  | { stage: 'asked' }
  | { stage: 'failed'; failure: Failure }
  | { stage: 'written' }
  | { stage: 'taken-up' }
  | { stage: 'refused'; reason: string }
  | { stage: 'stale' };

/** What a mark says; `busy` while the action is still waiting on an answer, so it is not settled. */
export type Mark = { text: string; tone: Tone; busy: boolean };

/** What each kind asks Katabatic to do, as the end of "to ..."; `target` is a Project's name, or a Child's id for abort. */
const TO: Record<RequestKind, (target: string) => string> = {
  'check-now': (project) => `check ${project} for work now`,
  'try-again': (project) => `try ${project} again now`,
  abort: (child) => `abort Child ${child}`,
};

// The closed list of src/requests.rs's `Refusal`, which keeps each word once it is named.
const REFUSALS: Record<string, string> = {
  'no-such-project': 'No configured Project has that name.',
  disabled: 'The Project is disabled.',
  asleep: 'The Project is outside its Awake window.',
  'rate-limited': "The Project's probe is rate limited.",
  stale: 'The request was older than requests.maxAge when Katabatic read it.',
  unreadable: 'Katabatic could not read the request.',
  'not-backing-off': 'The Project is not Backing off, so there is nothing to try again.',
  'no-such-child': 'No running Child has that identity: it has ended or never ran.',
  paused: 'The Project is Paused. Resume it first.',
};

/** Why Katabatic refused a Request. A later build may add a word, which is then named as it is. */
export const refusalText = (reason: string): string =>
  Object.hasOwn(REFUSALS, reason)
    ? (REFUSALS[reason] as string)
    : `Katabatic refused it for a reason this Dashboard has no wording for: ${reason}.`;

export function requestMark(kind: RequestKind, target: string, stage: RequestStage): Mark {
  const to = TO[kind](target);
  switch (stage.stage) {
    case 'asked':
      return { text: `Asking Katabatic to ${to}.`, tone: 'muted', busy: true };
    case 'failed':
      return { text: `Could not ask Katabatic to ${to}. ${failureText(stage.failure)}`, tone: 'failure', busy: false };
    case 'written':
      return { text: `Request to ${to} written. Waiting for Katabatic to take it up.`, tone: 'muted', busy: true };
    case 'taken-up':
      // The only place a Child is said to be aborting: nothing before Katabatic takes the Request up says it.
      if (kind === 'abort') return { text: `Aborting Child ${target}: Katabatic took up the request to abort it.`, tone: 'muted', busy: false };
      return { text: `Katabatic took up the request to ${to}.`, tone: 'muted', busy: false };
    case 'stale':
      return {
        text: `Katabatic did not answer the request to ${to} in time. It may not be running; try again.`,
        tone: 'warning',
        busy: false,
      };
    case 'refused':
      return {
        text: `Katabatic refused the request to ${to}. ${refusalText(stage.reason)}`,
        tone: 'warning',
        busy: false,
      };
  }
}

/** Why an action's POST did not do it: the API's `{"error": word}`, its `refused` reason (a pause the rules refuse), or no answer. */
export type Failure = { failed: 'error'; word: string } | { failed: 'refused'; word: string } | { failed: 'network' };

const ERRORS: Record<string, string> = {
  'not-running': 'Katabatic is not running, so nothing can be asked of it.',
  'stale-page': 'This page is out of date. Reload it and try again.',
  'cannot-write': 'The Dashboard could not write it under the state root.',
  'cannot-tell': 'The Dashboard could not tell whether Katabatic is running.',
  'no-description': 'The Applied build has no description to read the pause rules from.',
  'actions-off': 'Actions are turned off for this Dashboard.',
  'other-origin': 'The action came from another origin, so the Dashboard refused it.',
  'no-token': 'The action carried no token, so the Dashboard refused it. Reload the page.',
  'not-json': 'The Dashboard refused an action that was not JSON.',
  'too-large': 'The Dashboard refused an action that was too large.',
  'no-length': 'The Dashboard refused an action that gave no length.',
  'bad-body': 'The Dashboard did not understand the action.',
  'unreadable-answer': "The Dashboard's answer could not be read, so it may already have been done. Look at the page, then try again if it was not.",
};

const PAUSE_REFUSALS: Record<string, string> = {
  undeclared: 'No declared Project has that name.',
  disabled: 'The Project is disabled, so it cannot be paused.',
  'too-long': 'That is longer than the description allows a pause to be.',
  'ends-too-far': 'The pause would end later than the description allows.',
  'not-a-length': 'That is not a length: give a whole number of s, m, h or d, like 90m.',
};

export function failureText(failure: Failure): string {
  switch (failure.failed) {
    case 'network':
      return 'The Dashboard did not answer. Check that it is still running, then try again.';
    case 'error':
      if (/^http-\d+$/.test(failure.word)) {
        return `The Dashboard answered with status ${failure.word.slice('http-'.length)} and no reason, so nothing was done.`;
      }
      return Object.hasOwn(ERRORS, failure.word)
        ? (ERRORS[failure.word] as string)
        : `The Dashboard failed it for a reason this page has no wording for: ${failure.word}.`;
    case 'refused':
      return Object.hasOwn(PAUSE_REFUSALS, failure.word)
        ? (PAUSE_REFUSALS[failure.word] as string)
        : `The pause was refused for a reason this page has no wording for: ${failure.word}.`;
  }
}

export type PauseAction = 'pause' | 'resume';

/** How far a pause or resume has got. Done has no mark: the card's own state then shows the new pause. */
export type PauseStage = { stage: 'asked' } | { stage: 'done' } | { stage: 'failed'; failure: Failure };

export function pauseMark(action: PauseAction, project: string, stage: PauseStage): Mark | null {
  switch (stage.stage) {
    case 'asked':
      return { text: `${action === 'pause' ? 'Pausing' : 'Resuming'} ${project}.`, tone: 'muted', busy: true };
    case 'done':
      return null;
    case 'failed':
      return { text: `Could not ${action} ${project}. ${failureText(stage.failure)}`, tone: 'failure', busy: false };
  }
}

const accepted = object({ id: string, maxAge: number });
/** What a 202 answer to check-now or try-again says: the Request's id, and the whole seconds Katabatic has to answer it. */
export type Accepted = Decoded<typeof accepted>;

export const decodeAccepted = (json: unknown): Accepted => decodeWith(accepted, json);

/** What GET /api/v0/requests/<id> says became of a Request; the refusal is its one reason word. */
export type RequestAnswer = { answer: 'pending' } | { answer: 'accepted' } | { answer: 'refused'; reason: string };

// Where the event carries them: when it was read, and what it was for. The page knows both already.
const eventFields = { at: nullable(number), kind: nullable(string), target: nullable(string) };

const requestAnswer = oneOf(
  object({ answer: literal('pending') }),
  object({ answer: literal('accepted'), ...eventFields }),
  // The reason is any word, not only today's closed list, so a later build's word reaches `refusalText`.
  object({ answer: literal('refused'), ...eventFields, reason: string }),
  // A refusal this build has no word for: `written` is the word the event carries, when it is a plain one.
  object({ answer: literal('refused'), ...eventFields, reason: literal('unknown'), written: nullable(string) }),
);

export function decodeRequestAnswer(json: unknown): RequestAnswer {
  const decoded = decodeWith(requestAnswer, json);
  if (decoded.answer === 'pending') return { answer: 'pending' };
  if (decoded.answer === 'accepted') return { answer: 'accepted' };
  return { answer: 'refused', reason: 'written' in decoded ? (decoded.written ?? 'unknown') : decoded.reason };
}

const actionFailure = oneOf(object({ error: literal('refused'), refused: string }), object({ error: string }));

/** What an action's non-2xx JSON answer says; `error: "refused"` is a pause the rules refuse, with its reason. */
export function decodeActionFailure(json: unknown): Failure {
  const decoded = decodeWith(actionFailure, json);
  return 'refused' in decoded ? { failed: 'refused', word: decoded.refused } : { failed: 'error', word: decoded.error };
}

const projectState = object({ project: string, pause: nullable(livePause) });
/** What a 200 answer to pause or resume says: the Project and the pause it has now (`null` when it has none). */
export type ProjectState = Decoded<typeof projectState>;

export const decodeProjectState = (json: unknown): ProjectState => decodeWith(projectState, json);

const SEVERITY: Tone[] = ['muted', 'warning', 'failure'];

/** The marks a card has, said together in its one status region: busy if any is, and in the tone of the worst. */
export function statusMark(marks: (Mark | null)[]): Mark | null {
  const present = marks.filter((mark): mark is Mark => mark !== null);
  if (present.length === 0) return null;
  const worst = present.reduce((a, b) => (SEVERITY.indexOf(b.tone) > SEVERITY.indexOf(a.tone) ? b : a));
  return { text: present.map((mark) => mark.text).join(' '), tone: worst.tone, busy: present.some((mark) => mark.busy) };
}
