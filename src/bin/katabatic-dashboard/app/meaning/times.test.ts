import assert from 'node:assert/strict';
import { test } from 'node:test';
import { cardMoment, clockMoment, dayHeading, dayNumber } from './times.ts';

const at = (iso: string): number => Date.parse(iso) / 1000;

test('a clock time is shown as HH:MM in the zone, with the exact time and the instant behind it', () => {
  const cases: [string, string | undefined, { text: string; exact: string; iso: string }][] = [
    ['2026-01-02T23:30:00Z', 'UTC', { text: '23:30', exact: '2026-01-02 23:30:00 UTC', iso: '2026-01-02T23:30:00Z' }],
    ['2026-01-02T23:30:00Z', 'Europe/Berlin', { text: '00:30', exact: '2026-01-03 00:30:00 GMT+1', iso: '2026-01-02T23:30:00Z' }],
    ['2026-01-03T13:45:09Z', 'America/New_York', { text: '08:45', exact: '2026-01-03 08:45:09 EST', iso: '2026-01-03T13:45:09Z' }],
    ['2026-01-03T00:00:00Z', 'UTC', { text: '00:00', exact: '2026-01-03 00:00:00 UTC', iso: '2026-01-03T00:00:00Z' }],
  ];
  for (const [instant, zone, expected] of cases) {
    assert.deepEqual(clockMoment(at(instant), zone), expected, `${instant} ${zone}`);
  }
});

test('a day is headed Today, Yesterday, or by its weekday and date, in the zone', () => {
  const now = at('2026-12-23T00:00:30Z');
  const cases: [string, string | undefined, string][] = [
    ['2026-12-23T00:00:00Z', 'UTC', 'Today'],
    ['2026-12-22T23:59:59Z', 'UTC', 'Yesterday'],
    ['2026-12-21T09:30:00Z', 'UTC', 'Monday 21 December'],
    ['2026-01-02T23:30:00Z', 'UTC', 'Friday 2 January'],
    ['2026-01-02T23:30:00Z', 'Europe/Berlin', 'Saturday 3 January'],
    // 23:30Z on the 22nd is already the 23rd in Berlin, so it is Today and not Yesterday.
    ['2026-12-22T23:30:00Z', 'Europe/Berlin', 'Today'],
    ['2026-12-24T12:00:00Z', 'UTC', 'Thursday 24 December'],
    ['1970-01-01T00:00:00Z', 'UTC', 'Thursday 1 January'],
  ];
  for (const [instant, zone, heading] of cases) {
    assert.equal(dayHeading(dayNumber(at(instant), zone), dayNumber(now, zone)), heading, `${instant} ${zone}`);
  }
  assert.equal(dayHeading(null, dayNumber(now, 'UTC')), 'Unknown day');
});

test('a day before 1970 is still headed by its weekday', () => {
  const now = at('2026-12-23T00:00:30Z');
  const day = dayNumber(at('1969-12-28T12:00:00Z'), 'UTC');
  assert.equal(dayHeading(day, dayNumber(now, 'UTC')), 'Sunday 28 December');
});

test('a card time is the clock within a day either way, and names its day beyond it', () => {
  const now = at('2026-01-02T12:00:00Z');
  const cases: [string, string | undefined, string, string][] = [
    ['2026-01-02T03:04:05Z', 'UTC', '03:04', '2026-01-02 03:04:05 UTC'],
    ['2026-01-01T12:00:00Z', 'UTC', '12:00', '2026-01-01 12:00:00 UTC'],
    ['2026-01-03T12:00:00Z', 'UTC', '12:00', '2026-01-03 12:00:00 UTC'],
    ['2026-01-01T11:59:59Z', 'UTC', 'Thu 1 Jan 11:59', '2026-01-01 11:59:59 UTC'],
    ['2026-01-03T12:00:01Z', 'UTC', 'Sat 3 Jan 12:00', '2026-01-03 12:00:01 UTC'],
    ['2025-12-26T23:30:00Z', 'Europe/Berlin', 'Sat 27 Dec 00:30', '2025-12-27 00:30:00 GMT+1'],
  ];
  for (const [instant, zone, text, exact] of cases) {
    assert.deepEqual(cardMoment(at(instant), now, zone), { text, exact, iso: instant }, instant);
  }
});

// The cache lives for the whole process, so no other test in this file may format in the zones
// counted here, nor in the browser's own zone.
test('formatting many instants in one zone builds its formatter once', () => {
  const RealFormat = globalThis.Intl.DateTimeFormat;
  let constructed = 0;
  class CountingFormat extends RealFormat {
    constructor(...args: ConstructorParameters<typeof RealFormat>) {
      super(...args);
      constructed += 1;
    }
  }
  globalThis.Intl.DateTimeFormat = CountingFormat as typeof Intl.DateTimeFormat;
  try {
    for (let i = 0; i < 50; i += 1) {
      clockMoment(at('2026-03-01T00:00:00Z') + i * 60, 'Asia/Tokyo');
      dayNumber(at('2026-03-01T00:00:00Z') + i * 3600, 'Asia/Tokyo');
    }
    assert.equal(constructed, 1);
    clockMoment(at('2026-03-01T00:00:00Z'), 'Pacific/Auckland');
    clockMoment(at('2026-03-01T00:01:00Z'), 'Pacific/Auckland');
    assert.equal(constructed, 2);
    clockMoment(at('2026-03-01T00:00:00Z'));
    clockMoment(at('2026-03-01T00:01:00Z'));
    assert.equal(constructed, 3);
  } finally {
    globalThis.Intl.DateTimeFormat = RealFormat;
  }
});
