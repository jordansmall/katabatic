// The Events page, as `GET /api/v0/events` answers it (`Page` in api.rs). The fixture
// tests/fixtures/dashboard-api/events.json is written by the Rust tests from the same structs.
//
// A known event's fields are the library's `Event` (src/events.rs) as `typed` in api.rs reshapes
// them: times as epoch seconds, `issue` as a number, a PR or run URL as `pr` or `run`, an event's
// own `kind` as `childKind` or `requestKind`, and the text of tools and the OS left out.

import {
  array,
  boolean,
  DecodeError,
  decodeWith,
  isObject,
  literal,
  nullable,
  number,
  object,
  string,
  tagged,
  type Decoded,
  type Decoder,
  type Fields,
  type Shape,
} from './decode.ts';

// An optional field is one the Rust side leaves out when it is `None`: absent, never `null`.
type Spec = { required: Fields; optional: Fields };
type Read<S extends Spec> = Shape<S['required']> & Partial<Shape<S['optional']>>;

const fields = <R extends Fields, O extends Fields = {}>(required: R, optional?: O): { required: R; optional: O } => ({
  required,
  optional: optional ?? ({} as O),
});

/** An object of the spec's fields, those it may omit read only where they are present. */
const shaped =
  <S extends Spec>({ required, optional }: S): Decoder<Read<S>> =>
  (value, path) => {
    const written = Object.entries(optional).filter(([name]) => isObject(value) && Object.hasOwn(value, name));
    return object({ ...required, ...Object.fromEntries(written) })(value, path) as never;
  };

/**
 * An object that says which of its shapes it is by the word at `tag`; `tagged` from decode.ts,
 * but a case may also have optional fields, and no field may be anything else.
 */
const variants =
  <Tag extends string, C extends Record<string, Spec>>(
    tag: Tag,
    cases: C,
  ): Decoder<{ [K in keyof C & string]: { [T in Tag]: K } & Read<C[K]> }[keyof C & string]> =>
  (value, path) => {
    if (!isObject(value)) throw new DecodeError(path, 'expected an object');
    if (!Object.hasOwn(value, tag)) throw new DecodeError(`${path}.${tag}`, 'missing field');
    const word = literal(...Object.keys(cases))(value[tag], `${path}.${tag}`);
    const { required, optional } = cases[word] as Spec;
    return shaped({ required: { [tag]: literal(word), ...required }, optional })(value, path) as never;
  };

const requestKind = literal('check-now', 'try-again', 'abort');
export type RequestKind = Decoded<typeof requestKind>;

const refusal = literal(
  'no-such-project',
  'disabled',
  'asleep',
  'rate-limited',
  'stale',
  'unreadable',
  'not-backing-off',
  'no-such-child',
  'paused',
);
export type Refusal = Decoded<typeof refusal>;

// Who made a Request or a Pause. Only a value this build knows is here: an event with another
// is not drawn from its fields (it is `unreadable`).
const origin = tagged('via', { cli: { user: string }, dashboard: {} });
export type Origin = Decoded<typeof origin>;

const claimedIssue = object({ kind: string, issue: number });
const credentialFile = shaped(fields({ path: string, problem: string }, { line: number }));

const stamped = { id: string, at: number };
const known = <R extends Fields, O extends Fields = {}>(required: R, optional?: O) =>
  fields({ ...stamped, ...required }, optional);

const inSlot = { project: string, slot: number, child: number };
const inSlotOptional = { childId: string };
// A Child names the issue it works or, for a security Child, its source: at most one of them.
const namesWork = { issue: number, source: string };
const leftover = known(
  { ...inSlot, childLog: string },
  { ...inSlotOptional, ...namesWork },
);
const identity = { pin: string, spindriftVersion: string };
const identityOptional = { configurationRevision: string, modelAccount: string };
const project = known({ project: string });

const byKind = variants('kind', {
  'child-started': known(
    { ...inSlot, childKind: string, childLog: string, ...identity },
    { ...inSlotOptional, ...identityOptional },
  ),
  'child-adopted': known(
    { ...inSlot, childId: string, childKind: string, childLog: string, ...identity },
    { ...identityOptional, issue: number, startedAt: number },
  ),
  'leftover-child-gone': leftover,
  'leftover-child-asked-to-stop': leftover,
  'leftover-child-ended': leftover,
  'child-not-started': known({ ...inSlot, childKind: string, why: string }, inSlotOptional),
  'child-claimed': known(inSlot, { ...inSlotOptional, ...namesWork, recordId: string }),
  'image-build-started': known(inSlot, inSlotOptional),
  'image-build-finished': known(inSlot, inSlotOptional),
  'box-started': known(inSlot, { ...inSlotOptional, ...namesWork, phase: string, passLog: string }),
  'waiting-out-a-limit': known(inSlot, { ...inSlotOptional, ...namesWork, reset: number }),
  'waiting-out-a-limit-ended': known(inSlot, { ...inSlotOptional, ...namesWork, reset: number }),
  'waiting-on-ci': known({ ...inSlot, issue: number, pr: number }, { ...inSlotOptional, run: number }),
  'recover-outcome': known({ project: string, issue: number, outcome: string }),
  'child-ended': known(
    { ...inSlot, exit: string, childLog: string, passLogs: array(string), stoppedOnRequest: boolean },
    {
      ...inSlotOptional,
      ...namesWork,
      code: number,
      signal: number,
      reason: string,
      timeLimitSeconds: number,
      outcome: string,
      recover: string,
      note: string,
      pr: number,
    },
  ),
  'report-line-undecodable': known(inSlot, inSlotOptional),
  'turn-expired': known(inSlot, inSlotOptional),
  'box-built': known({ project: string, result: string, output: string, seconds: number }),
  'foreign-claims-changed': known({ project: string, issues: array(claimedIssue) }),
  'external-blockers-changed': known({
    project: string,
    issues: array(shaped(fields({ issue: number, blocker: string, state: string }, { project: string }))),
  }),
  'pool-resized': known({ from: number, to: number }),
  'model-account-limited': known({}, { account: string }),
  'model-account-released': known({}, { account: string }),
  'project-asleep': project,
  'project-awake': project,
  'backing-off': project,
  'backing-off-ended': project,
  'demand-changed': known({ project: string, research: number, work: number, recover: number }),
  'probe-failed': known(
    { project: string, cause: string },
    { code: number, signal: number, timeLimitSeconds: number, output: string },
  ),
  'probe-rate-limited': known({ project: string, output: string }, { reset: number }),
  'probe-recovered': project,
  'sweep-failed': known({ project: string }, { output: string }),
  'sweep-recovered': project,
  'late-merge-recorded': known({ project: string, issue: number }),
  'pr-merged': known(
    { project: string, issue: number, late: boolean },
    { slot: number, child: number, childId: string, pr: number },
  ),
  'request-accepted': known({ request: string, requestKind, target: string, origin }),
  'request-refused': known(
    { request: string, reason: refusal },
    { requestKind, target: string, origin },
  ),
  'trial-brought-forward': known({ project: string, request: string }),
  paused: known({ project: string, ends: number }, { made: number, origin }),
  resumed: project,
  'pause-expired': known({ project: string, ends: number }),
  stopping: known({}),
  'began-waiting-to-replace-itself': known({ running: string, applied: string }),
  'replacement-cancelled': known({ running: string, applied: string }),
  'replacement-failed': known({ running: string, applied: string }),
  replaced: known({ old: string, new: string, children: number }),
  'events-lost': known({ count: number, from: number, to: number }),

  // A line that is not one of this build's events, as `Other` in api.rs.
  unknown: fields({ id: string, event: nullable(string), line: string }),
  unreadable: fields({ id: string, event: nullable(string), line: nullable(string) }),
  'not-built-for': fields({ id: string, line: string }),
  'not-json': fields({ id: string, line: string }),
});

// A Hold's cause is a second tag beside `kind`, so these are read by `cause` once `kind` says so.
const heldFields = { ...stamped, kind: literal('held'), project: string };
const held = variants('cause', {
  credentials: fields({ ...heldFields, need: array(array(string)), files: array(credentialFile) }),
  'foreign-claim': fields(
    { ...heldFields, issues: array(claimedIssue), history: string },
    { stampedAt: number },
  ),
  box: fields(heldFields),
  runtime: fields(heldFields),
  'model-account': fields(heldFields),
  // A cause a newer build wrote, by its word when it is a plain one.
  unknown: fields({ ...heldFields, name: nullable(string) }),
});

const endedFields = { ...stamped, kind: literal('hold-ended'), project: string };
const holdEnded = variants('cause', {
  credentials: fields(endedFields),
  'foreign-claim': fields({ ...endedFields, issues: array(claimedIssue) }),
  runtime: fields(endedFields),
  box: fields({ ...endedFields, output: string }),
  unknown: fields({ ...endedFields, name: nullable(string) }),
});

const entry: Decoder<Decoded<typeof byKind> | Decoded<typeof held> | Decoded<typeof holdEnded>> = (value, path) => {
  const kind = isObject(value) ? value.kind : undefined;
  if (kind === 'held') return held(value, path);
  if (kind === 'hold-ended') return holdEnded(value, path);
  return byKind(value, path);
};
export type Entry = Decoded<typeof entry>;
/** One entry of the Events feed, as other resources (a Child's image builds) carry it. */
export const decodeEntry: Decoder<Entry> = entry;

const filter = object({ project: nullable(string), kind: nullable(string), routine: boolean });
export type EventsFilter = Decoded<typeof filter>;

const page = object({
  events: array(entry),
  filter,
  size: number,
  before: nullable(string),
  through: nullable(string),
  older: nullable(string),
  capped: boolean,
  cap: number,
  projects: array(string),
  readAny: boolean,
});
export type EventsPage = Decoded<typeof page>;

export const decodeEventsPage = (json: unknown): EventsPage => decodeWith(page, json);
