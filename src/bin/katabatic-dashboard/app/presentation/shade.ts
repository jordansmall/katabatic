// A shade's inline style lasts only for its duration: a leftover height would hold the section at that size as
// its log grows. Chromium keeps `style=""` after a bare removeAttribute unless the attribute is read first.
export function unstyle(el: HTMLElement): void {
  el.getAttribute('style');
  el.removeAttribute('style');
}

/**
 * Draws `el` from one height to another with the stylesheet's height transition, then drops the inline style.
 * The stylesheet is the only source of the duration; a zero one (reduced motion) draws nothing. The timer is a
 * ceiling over it, so a transitionend that never comes cannot leave the height set. With `follow`, the target
 * moves to the content's height as that grows under the draw, so logs that load after it starts are drawn in.
 */
export function draw(el: HTMLElement, from: string, to: string, follow = false): Promise<void> {
  const seconds = parseFloat(getComputedStyle(el).transitionDuration);
  if (!(seconds > 0)) return Promise.resolve();
  return new Promise((resolve) => {
    let ceiling: ReturnType<typeof setTimeout> | undefined;
    const growth = new MutationObserver(() => {
      const style = getComputedStyle(el);
      const padding = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom);
      el.style.height = `${el.scrollHeight - padding}px`;
    });
    const done = (event?: Event): void => {
      if (event !== undefined && (event.target !== el || (event as TransitionEvent).propertyName !== 'height')) return;
      // Setting a new target cancels the transition it replaces, and that one is not the end of the shade.
      const replaced = el.getAnimations().some((a) => a instanceof CSSTransition && a.transitionProperty === 'height');
      if (event?.type === 'transitioncancel' && replaced) return;
      clearTimeout(ceiling);
      growth.disconnect();
      el.removeEventListener('transitionend', done);
      el.removeEventListener('transitioncancel', done);
      unstyle(el);
      resolve();
    };
    el.addEventListener('transitionend', done);
    el.addEventListener('transitioncancel', done);
    ceiling = setTimeout(done, 2 * seconds * 1000 + 100);
    el.style.height = from;
    el.style.overflow = 'hidden';
    void el.offsetHeight; // the starting height must be rendered, or there is nothing to transition from
    el.style.height = to;
    if (follow) growth.observe(el, { childList: true, characterData: true, subtree: true });
  });
}

/** Draws the logs down from closed (only their padding showing) to the size they have, which grows as their text loads. */
export function shadeOpen(el: HTMLElement): Promise<void> {
  const height = parseFloat(getComputedStyle(el).height);
  return height > 0 ? draw(el, '0px', `${height}px`, true) : Promise.resolve();
}

/**
 * Draws the logs back up to nothing, for the swap that removes them. A shade still drawing is not reversed: its own
 * listener would unstyle this one midway.
 */
export function shadeClose(el: HTMLElement): Promise<void> {
  const height = parseFloat(getComputedStyle(el).height);
  return el.hasAttribute('style') || !(height > 0) ? Promise.resolve() : draw(el, `${height}px`, '0px');
}
