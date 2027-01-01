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
