import assert from 'node:assert/strict';
import { test } from 'node:test';
import { agoMoment, cardMoment, clockMoment, dayHeading, dayNumber } from './times.ts';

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

test('a relative time is the ago wording, with the exact time behind it; the future is as fresh as now', () => {
  const written = at('2026-01-02T12:00:00Z');
  const exact = '2026-01-02 12:00:00 UTC';
  const iso = '2026-01-02T12:00:00Z';
  const cases: [number, string][] = [
    [written + 3, 'just now'],
    [written + 180, '3 minutes ago'],
    [written + 3600, '1 hour ago'],
    [written - 90, 'just now'],
  ];
  for (const [now, text] of cases) assert.deepEqual(agoMoment(written, now, 'UTC'), { text, exact, iso }, text);
});

test('a day is headed Today, Yesterday, or by its weekday and date, in the zone', () => {
  const now = at('2026-12-23T00:00:30Z');
  const cases: [string, string | undefined, string][] = [
    ['2026-12-23T00:00:00Z', 'UTC', 'Today'],
    ['2026-12-22T23:59:59Z', 'UTC', 'Yesterday'],
    ['2026-12-21T09:30:00Z', 'UTC', 'Monday 21 December'],
    ['2026-01-02T23:30:00Z', 'UTC', 'Friday 2 January'],
    ['2026-01-02T23:30:00Z', 'Europe/Berlin', 'Saturday 3 January'],
    // Berlin is already on the 23rd at now, so the 22nd is Yesterday and not Today.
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
