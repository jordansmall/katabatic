/**
 * The keys in `keys` that a Live refresh brings and `drawn` did not hold. `null` is no settled draw yet (the page's
 * first, or the Ledger come to from another page), which brings every card at once and animates none.
 */
export function arrivals(drawn: ReadonlySet<string> | null, keys: readonly string[]): Set<string> {
  return new Set(drawn === null ? [] : keys.filter((key) => !drawn.has(key)));
}

/**
 * Starts the arrival motion on `el`, the card just added: the stylesheet draws it from a zero height to the one the
 * card has, which it can only be told, as a height cannot move to `auto`. Both the attribute and the height go once
 * the motion is over, or at once where the stylesheet draws none (reduced motion), so that a later draw starts nothing.
 */
export function arrive(el: HTMLElement): void {
  const height = parseFloat(getComputedStyle(el).height);
  if (!(height > 0)) return;
  el.style.setProperty('--card-height', `${height}px`);
  el.dataset.fade = 'in';
  const done = (): void => {
    delete el.dataset.fade;
    el.style.removeProperty('--card-height');
    if (el.getAttribute('style') === '') el.removeAttribute('style');
  };
  // A cancelled animation settles too, so the attribute cannot outlast its card.
  void Promise.allSettled(el.getAnimations().map((animation) => animation.finished)).then(done);
}

/** A card the Running list draws: `id` is its Preact key, `key` the Child's; a leaving card keeps what it last showed. */
export interface Held<T> {
  id: string;
  key: string;
  card: T;
  opened: boolean;
  leaving: boolean;
  serial: number;
}

/**
 * The cards to draw given those drawn before and the live ones. A card whose Child has gone stays leaving in its
 * place, under an id of its own so that a Child that comes back is a new card and not the leaving one revived. The
 * leaver's new id remounts its card, dropping its focus, open abort dialog and abort state, which is fine as a
 * leaving card is inert.
 */
export function hold<T>(previous: readonly Held<T>[], cards: readonly { key: string; card: T; opened: boolean }[], motion: boolean): Held<T>[] {
  const keys = new Set(cards.map((c) => c.key));
  // Each leaver with the place it held among the previous cards, so that it is drawn before the card that followed it.
  const leavers: { at: number; held: Held<T> }[] = [];
  previous.forEach((p, at) => {
    if (p.leaving) leavers.push({ at, held: p });
    else if (!keys.has(p.key) && motion && !p.opened) {
      const serial = 1 + Math.max(0, ...previous.filter((o) => o.key === p.key).map((o) => o.serial));
      leavers.push({ at, held: { ...p, id: `${p.key}~out${serial}`, leaving: true, serial } });
    }
  });
  const out: Held<T>[] = [];
  let flushed = 0;
  for (const { key, card, opened } of cards) {
    const at = previous.findIndex((p) => !p.leaving && p.key === key);
    while (at >= 0 && flushed < leavers.length && leavers[flushed].at < at) out.push(leavers[flushed++].held);
    out.push({ id: key, key, card, opened, leaving: false, serial: 0 });
  }
  while (flushed < leavers.length) out.push(leavers[flushed++].held);
  return out;
}

/**
 * Starts the leaving motion on `el`, a card kept after its Child finished: the stylesheet fades it where it is, then
 * closes its height, border and gap, and it resolves once that is over. The height is told to the stylesheet for the
 * reason `arrive` tells it. Where the stylesheet draws nothing it resolves at once, and the timer is a ceiling over
 * the motion, so that one that never settles cannot keep the card.
 */
export function leave(el: HTMLElement): Promise<void> {
  const height = parseFloat(getComputedStyle(el).height);
  if (height > 0) el.style.setProperty('--card-height', `${height}px`);
  el.dataset.fade = 'out';
  const animations = el.getAnimations();
  const ends = animations.map((animation) => Number(animation.effect?.getComputedTiming().endTime ?? 0));
  let ceiling: ReturnType<typeof setTimeout> | undefined;
  const timeout = new Promise<void>((resolve) => {
    // Well past the motion's own end, so that a busy main thread does not cut a real leave short, yet one that never settles still goes.
    ceiling = setTimeout(resolve, 2 * Math.max(0, ...ends) + 100);
  });
  const settled = Promise.allSettled(animations.map((animation) => animation.finished)).then(() => undefined);
  return Promise.race([settled, timeout]).finally(() => clearTimeout(ceiling));
}
