// Every time the page shows has an exact time behind it: the text shown, the same instant in full
// with its zone, and the ISO instant a `<time datetime>` takes. Zones are IANA names; the
// browser's own when absent.

export type Moment = {
  /** What the page shows. */
  text: string;
  /** The instant as `YYYY-MM-DD HH:MM:SS` and the zone's name. */
  exact: string;
  iso: string;
};

// Constructing an Intl.DateTimeFormat is costly and the page redraws every second, so each zone's is built once.
const formats = new Map<string | undefined, Intl.DateTimeFormat>();

const fullFormat = (zone: string | undefined): Intl.DateTimeFormat => {
  let format = formats.get(zone);
  if (!format) {
    format = new Intl.DateTimeFormat('en-CA', {
      timeZone: zone,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
      hourCycle: 'h23',
      timeZoneName: 'short',
    });
    formats.set(zone, format);
  }
  return format;
};

/** The parts of an instant on the clock in `zone`, by their `Intl` names. */
export function clockParts(seconds: number, zone?: string): Record<string, string> {
  return Object.fromEntries(fullFormat(zone).formatToParts(seconds * 1000).map((part) => [part.type, part.value]));
}

const exactText = (seconds: number, zone?: string): string => {
  const p = clockParts(seconds, zone);
  return `${p.year}-${p.month}-${p.day} ${p.hour}:${p.minute}:${p.second} ${p.timeZoneName}`;
};

const isoText = (seconds: number): string => new Date(seconds * 1000).toISOString().replace('.000Z', 'Z');

/** `HH:MM` on the clock in `zone`. */
export function clockMoment(seconds: number, zone?: string): Moment {
  const p = clockParts(seconds, zone);
  return { text: `${p.hour}:${p.minute}`, exact: exactText(seconds, zone), iso: isoText(seconds) };
}

const DAY = 86400;
export const WEEKDAYS = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];
export const MONTHS = [
  'January', 'February', 'March', 'April', 'May', 'June',
  'July', 'August', 'September', 'October', 'November', 'December',
];

/** Whole days since 1970-01-01 (a Thursday) on the calendar in `zone`. */
export function dayNumber(seconds: number, zone?: string): number {
  const p = clockParts(seconds, zone);
  return Date.UTC(Number(p.year), Number(p.month) - 1, Number(p.day)) / (DAY * 1000);
}

/** The heading of a day, relative to `today`; `Unknown day` for a day that could not be placed. */
export function dayHeading(day: number | null, today: number): string {
  if (day === null) return 'Unknown day';
  if (day === today) return 'Today';
  if (day + 1 === today) return 'Yesterday';
  const date = new Date(day * DAY * 1000);
  return `${WEEKDAYS[(((day + 3) % 7) + 7) % 7]} ${date.getUTCDate()} ${MONTHS[date.getUTCMonth()]}`;
}

/** The clock within a day of `now` either way, else with its weekday and date: `Fri 2 Jan 03:04`. */
export function cardMoment(seconds: number, now: number, zone?: string): Moment {
  const clock = clockMoment(seconds, zone);
  if (Math.abs(now - seconds) <= DAY) return clock;
  const day = dayNumber(seconds, zone);
  const weekday = WEEKDAYS[(((day + 3) % 7) + 7) % 7]?.slice(0, 3);
  const month = MONTHS[new Date(day * DAY * 1000).getUTCMonth()]?.slice(0, 3);
  const date = new Date(day * DAY * 1000).getUTCDate();
  return { ...clock, text: `${weekday} ${date} ${month} ${clock.text}` };
}
