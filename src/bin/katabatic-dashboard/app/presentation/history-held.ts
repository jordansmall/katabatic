import type { HistoryDay, HistoryRow } from '../meaning/history.ts';
import type { Held } from './arrival.ts';

export type HeadingItem = { kind: 'heading'; day: { key: string; heading: string } };
export type RowItem = { kind: 'row'; row: HistoryRow };
/** What the History list holds: a day's heading or one of its rows, in one flat list so that a day leaves with its last row. */
export type HistoryItem = HeadingItem | RowItem;

/**
 * The items `hold` takes for `days`, and the keys of those that may arrive. A row is keyed by its day as well as its
 * own id, so a row that moves to another day leaves the one and arrives in the other instead of being regrouped
 * under the wrong heading. The key parts are JSON because day keys hold `#`, and a heading's `day:` cannot equal
 * a row's `[`.
 *
 * `opened` removes an item without a fade. A keyless Child has no identity to leave by, and a row with its logs
 * open must not fade under them; neither arrives. A heading is opened when all of its rows are, as they go at
 * once and a heading left leaving alone would linger over nothing.
 */
export function heldItems(days: readonly HistoryDay[], logsOpen: boolean): { cards: { key: string; card: HistoryItem; opened: boolean }[]; keys: string[] } {
  const cards: { key: string; card: HistoryItem; opened: boolean }[] = [];
  const keys: string[] = [];
  for (const day of days) {
    const rows = day.rows.map((row, at) => {
      const id = row.id;
      const key = JSON.stringify([row.type, day.key, id ?? at]);
      const opened = id === null || (row.type === 'child' && row.work.log?.shown === true && logsOpen);
      return { key, card: { kind: 'row', row } as RowItem, opened };
    });
    const heading = { key: `day:${day.key}`, card: { kind: 'heading', day: { key: day.key, heading: day.heading } } as HeadingItem, opened: rows.every((r) => r.opened) };
    for (const card of [heading, ...rows]) {
      cards.push(card);
      if (!card.opened) keys.push(card.key);
    }
  }
  return { cards, keys };
}

/** A day to draw: its heading, none for rows that precede any, and its rows. */
export interface HeldDay {
  heading: Held<HeadingItem> | null;
  rows: Held<RowItem>[];
}

/** `held` back into days: each heading starts one, and the rows after it, leaving ones among them, are its own. */
export function regroup(held: readonly Held<HistoryItem>[]): HeldDay[] {
  const days: HeldDay[] = [];
  for (const h of held) {
    if (h.card.kind === 'heading') days.push({ heading: h as Held<HeadingItem>, rows: [] });
    else {
      if (days.length === 0) days.push({ heading: null, rows: [] });
      days[days.length - 1].rows.push(h as Held<RowItem>);
    }
  }
  return days;
}
