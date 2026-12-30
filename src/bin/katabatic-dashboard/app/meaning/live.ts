// The Live view, as `GET /api/live` answers it (`Live` in api.rs). The fixture
// tests/fixtures/dashboard-api/live.json is written by the Rust tests from the same structs.

import {
  array,
  boolean,
  decodeWith,
  literal,
  nullable,
  number,
  object,
  oneOf,
  record,
  string,
  tagged,
  type Decoded,
} from './decode.ts';

// Which of the read model's cases there is no page for (`Case` in api.rs).
const unavailableCase = literal('missing', 'unopenable', 'unreadable', 'no-views');
export type UnavailableCase = Decoded<typeof unavailableCase>;

// What a part of an answer that rests on the Events database is when it cannot be read; also the
// whole body of a 503, from any resource.
const notAvailable = object({ unavailable: unavailableCase });
export type NotAvailable = Decoded<typeof notAvailable>;
export const decodeNotAvailable = (json: unknown): NotAvailable => decodeWith(notAvailable, json);

const statusFile = oneOf(
  object({ written: nullable(number), age: nullable(number) }),
  object({ unreadable: literal('missing', 'unreadable', 'not-json') }),
);
export type StatusFile = Decoded<typeof statusFile>;

const holderFields = {
  project: nullable(string),
  child: nullable(number),
  id: nullable(string),
  issue: nullable(number),
  leftover: boolean,
};
const holder = object(holderFields);
export type SlotHolder = Decoded<typeof holder>;

const slot = object({ slot: nullable(number), state: string, holder: nullable(holder) });
export type LiveSlot = Decoded<typeof slot>;

const pool = object({
  size: nullable(number),
  slots: array(slot),
  startingTurn: nullable(object({ child: nullable(number), since: nullable(number) })),
});
export type LivePool = Decoded<typeof pool>;

const child = object({
  slot: nullable(number),
  ...holderFields,
  kind: nullable(string),
  startedAt: nullable(number),
  phase: nullable(string),
  building: boolean,
  ciWait: nullable(object({ pr: nullable(number), run: nullable(number) })),
  waiting: nullable(object({ reset: nullable(number) })),
  /** The last three lines of its Child log, as text an external tool wrote. */
  peek: nullable(string),
});
export type LiveChild = Decoded<typeof child>;

// Why a Project is Held, by `cause`. `unknown` is a cause a newer build wrote, by its word.
const hold = tagged('cause', {
  credentials: {
    need: array(array(string)),
    files: array(object({ path: string, problem: string, line: nullable(number) })),
  },
  'foreign-claim': {
    issues: array(object({ kind: string, issue: nullable(number) })),
    history: nullable(string),
    stampedAt: nullable(number),
  },
  box: {},
  runtime: {},
  'model-account': {},
  unknown: { name: nullable(string) },
});
export type Hold = Decoded<typeof hold>;

export const livePause = object({
  made: nullable(number),
  origin: nullable(
    object({ via: literal('cli', 'dashboard'), user: nullable(string) }),
  ),
  ends: nullable(number),
});
export type LivePause = Decoded<typeof livePause>;

const project = object({
  name: string,
  enabled: nullable(boolean),
  asleep: boolean,
  held: array(hold),
  pause: nullable(livePause),
  tracker: nullable(object({ name: string, scope: string })),
  weight: nullable(number),
  cap: nullable(number),
  running: nullable(number),
  probeFailed: boolean,
  probeIntervalSeconds: nullable(number),
  sweepFailing: boolean,
  lastSweep: nullable(object({ ended: nullable(number), succeeded: boolean })),
  backingOff: nullable(object({ failures: number, nextTrial: nullable(number) })),
  // By the kind asked about: `recover`, `research` or `work`.
  demand: record(object({ count: nullable(number), asked: nullable(number), failed: boolean })),
  externalBlockers: array(
    object({ issue: string, blocker: string, project: nullable(string), state: string }),
  ),
  heldOnRoute: number,
  olderBuildChildren: array(
    object({ child: nullable(number), slot: nullable(number), build: string }),
  ),
  pin: nullable(string),
  spindriftVersion: nullable(string),
  awakeWindow: nullable(
    array(object({ start: string, end: string, days: nullable(array(string)) })),
  ),
});
export type LiveProject = Decoded<typeof project>;

const usage = oneOf(
  object({
    bucketSeconds: number,
    buckets: array(
      object({
        start: number,
        segments: nullable(array(object({ project: string, value: number }))),
      }),
    ),
    summary: nullable(object({ busiest: number, total: number, mean: number })),
  }),
  notAvailable,
);
export type LiveUsage = Decoded<typeof usage>;

const live = object({
  status: statusFile,
  actions: boolean,
  pool: nullable(pool),
  children: array(child),
  events: nullable(notAvailable),
  usage,
  projects: array(project),
  // The current ETag of each list, quotes included, to send back as If-None-Match; keyed by list.
  versions: object({ events: string, projects: string, history: string }),
});
export type Live = Decoded<typeof live>;

export const decodeLive = (json: unknown): Live => decodeWith(live, json);
