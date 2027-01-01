import { shadeClose, unstyle } from './shade.ts';

const noop = (): void => {};

const px = (n: number): string => `${n}px`;

const lastThree = (text: string): string => text.trimEnd().split('\n').slice(-3).map((line) => line.trimEnd()).join('\n');

/** Whether the last three lines of `logs` read the same as `peek`'s, so the pixels of one already are the other's. */
export const sameLastLines = (logs: string, peek: string): boolean => lastThree(logs) === lastThree(peek);

/**
 * Closes the open logs of a Running card by drawing them down into the card's peek, so the card goes from its open
 * size to its closed one without dipping under it. Resolves when the logs are ready to be swapped for the peek, with
 * the undo of what was done to the page, for a move that a newer one has overtaken. A card with no peek draws its logs
 * up to nothing; with reduced motion nothing is drawn, and the swap is one draw.
 *
 * The Panel keeps its sides: only its height and bottom padding move, and the log view's own padding carries its text
 * onto the peek's text box. Every duration is the stylesheet's, read from the computed style of `[data-fold]`.
 */
export async function foldClose(logs: HTMLElement): Promise<() => void> {
  const card = logs.parentElement;
  const peek = card?.closest('section[data-part="running"]') ? card.querySelector<HTMLElement>(':scope > pre.peek') : null;
  if (card === null || peek === null) {
    await shadeClose(logs);
    return noop;
  }
  // A close already under way is not folded a second time; an inline style also marks a Panel still drawing open,
  // which is swapped undrawn, as shadeClose does.
  if (logs.hasAttribute('data-fold') || logs.hasAttribute('style')) return noop;

  const scroller = logs.querySelector<HTMLElement>('pre[data-log], ol[data-readable]');
  const tabs = logs.querySelector<HTMLElement>('.tabs');
  const scrolledTo = scroller?.scrollTop ?? 0;
  const release = (): void => {
    card.style.position = '';
    if (card.style.length === 0) unstyle(card);
  };
  const pin = (): void => {
    if (scroller !== null) scroller.scrollTop = scroller.scrollHeight;
  };
  const undo = (): void => {
    logs.removeAttribute('data-fold');
    peek.removeAttribute('data-fold');
    unstyle(peek);
    for (const el of [logs, scroller, tabs]) if (el) unstyle(el);
    release();
    // As the page now draws it: a newer move may have closed the card, which brings its peek back.
    peek.hidden = card.querySelector(':scope > section[data-part="open-child"]') !== null;
    if (scroller !== null) scroller.scrollTop = scrolledTo;
  };

  // The peek's text box, measured before anything moves: the log view's text is drawn onto exactly this box.
  peek.hidden = false;
  const peeked = getComputedStyle(peek);
  const target = peek.getBoundingClientRect().height;
  const peekPadding = { left: parseFloat(peeked.paddingLeft), right: parseFloat(peeked.paddingRight), bottom: parseFloat(peeked.paddingBottom) };
  const muted = peeked.color;
  peek.hidden = true;

  const panel = getComputedStyle(logs);
  const panelSides = { left: parseFloat(panel.paddingLeft), right: parseFloat(panel.paddingRight) };
  const from = parseFloat(panel.height);

  // The start is laid out with transitions off, so adding the layout and the mask at rest draws nothing.
  logs.style.transition = 'none';
  if (scroller !== null) scroller.style.transition = 'none';
  logs.setAttribute('data-fold', '');
  logs.style.height = px(from);
  if (scroller !== null) {
    // The peek has no scrollbar: it goes as the close starts, its width given to the padding so no line re-wraps.
    const box = getComputedStyle(scroller);
    const bar = scroller.offsetWidth - scroller.clientWidth - parseFloat(box.borderLeftWidth) - parseFloat(box.borderRightWidth);
    scroller.style.overflowY = 'hidden';
    scroller.style.paddingRight = px(parseFloat(box.paddingRight) + bar);
  }
  pin();
  void logs.offsetHeight;

  logs.style.transition = '';
  if (scroller !== null) scroller.style.transition = '';
  const seconds = parseFloat(getComputedStyle(logs).transitionDuration);
  if (!(seconds > 0)) {
    undo();
    return noop;
  }

  const height = Math.max(0, target - peekPadding.bottom);
  logs.style.height = px(height);
  logs.style.paddingBottom = px(peekPadding.bottom);
  logs.style.color = muted;
  logs.style.setProperty('mask-position', '0 0');
  logs.style.setProperty('-webkit-mask-position', '0 0');
  if (tabs !== null) tabs.style.opacity = '0';
  if (scroller !== null) {
    scroller.style.paddingLeft = px(Math.max(0, peekPadding.left - panelSides.left));
    scroller.style.paddingRight = px(Math.max(0, peekPadding.right - panelSides.right));
    scroller.style.paddingTop = '0px';
    scroller.style.paddingBottom = '0px';
    scroller.style.borderWidth = '0px';
    scroller.style.borderColor = 'transparent';
    scroller.style.backgroundColor = 'transparent';
  }

  // Its scroll height changes as its padding moves, so the newest lines are held at the bottom on every frame.
  let frame = 0;
  const follow = (): void => {
    pin();
    frame = requestAnimationFrame(follow);
  };
  void logs.offsetHeight;
  // With nothing to draw in height, the other transitions are the wait; none at all is the end.
  const others = logs.getAnimations().some((a) => a instanceof CSSTransition && a.transitionProperty === 'height')
    ? undefined
    : Promise.allSettled(logs.getAnimations({ subtree: true }).map((a) => a.finished));
  const waited = transitioned(logs, 'height', seconds, others);
  follow();
  await waited;
  cancelAnimationFrame(frame);
  // A newer move already swapped the logs out and drew the card closed: nothing is left to hand over.
  if (!logs.isConnected) return undo;
  pin();

  // The handover: the peek is shown and the Panel laid over it, its top at the peek's, measured in fractions as a
  // whole-pixel offset would leave a step.
  card.style.position = 'relative';
  peek.hidden = false;
  const top = peek.getBoundingClientRect().top - card.getBoundingClientRect().top - card.clientTop;
  logs.style.position = 'absolute';
  logs.style.insetInline = '0';
  logs.style.top = px(top);
  // Where the last lines read the same the pixels already match, and the logs go at once. Otherwise the two are
  // crossfaded, the card held relative until the logs are gone. The swap that removes them follows.
  if (!sameLastLines(scroller?.textContent ?? logs.textContent ?? '', peek.textContent ?? '')) await crossfade(logs, peek);
  logs.style.display = 'none';
  peek.removeAttribute('data-fold');
  unstyle(peek);
  release();
  return undo;
}

/**
 * Resolves when `el`'s own transition of `property` ends or is cancelled, or when `early` settles, or at a ceiling over
 * the stylesheet's `seconds`, so a transitionend that never comes cannot hold the page.
 */
function transitioned(el: HTMLElement, property: string, seconds: number, early?: Promise<unknown>): Promise<void> {
  return new Promise<void>((resolve) => {
    const done = (event?: Event): void => {
      if (event !== undefined && (event.target !== el || (event as TransitionEvent).propertyName !== property)) return;
      clearTimeout(ceiling);
      el.removeEventListener('transitionend', done);
      el.removeEventListener('transitioncancel', done);
      resolve();
    };
    const ceiling = setTimeout(done, 2 * seconds * 1000 + 100);
    el.addEventListener('transitionend', done);
    el.addEventListener('transitioncancel', done);
    void early?.then(() => done());
  });
}

/** Fades the Panel out over the peek, which fades in under it, for the stylesheet's duration of the peek's fade. */
async function crossfade(logs: HTMLElement, peek: HTMLElement): Promise<void> {
  // Out of the transition's reach while it is set to nothing, or the peek would fade out before it fades in.
  peek.style.opacity = '0';
  void peek.offsetHeight;
  peek.setAttribute('data-fold', '');
  const seconds = parseFloat(getComputedStyle(peek).transitionDuration);
  if (!(seconds > 0)) return;
  const faded = transitioned(peek, 'opacity', seconds);
  // Both start from what they show now, so the transitions have a before to run from.
  void peek.offsetHeight;
  peek.style.opacity = '1';
  logs.style.opacity = '0';
  await faded;
}
