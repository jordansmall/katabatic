import { shadeClose, unstyle } from './shade.ts';

const noop = (): void => {};

const px = (n: number): string => `${n}px`;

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
  // A close already under way is not folded a second time.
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

  await new Promise<void>((resolve) => {
    let frame = 0;
    let ceiling: ReturnType<typeof setTimeout> | undefined;
    const done = (event?: Event): void => {
      if (event !== undefined && (event.target !== logs || (event as TransitionEvent).propertyName !== 'height')) return;
      cancelAnimationFrame(frame);
      clearTimeout(ceiling);
      logs.removeEventListener('transitionend', done);
      logs.removeEventListener('transitioncancel', done);
      resolve();
    };
    // Its scroll height changes as its padding moves, so the newest lines are held at the bottom on every frame.
    const follow = (): void => {
      pin();
      frame = requestAnimationFrame(follow);
    };
    logs.addEventListener('transitionend', done);
    logs.addEventListener('transitioncancel', done);
    // A ceiling over the stylesheet's duration, so a transitionend that never comes cannot hold the page.
    ceiling = setTimeout(done, 2 * seconds * 1000 + 100);
    void logs.offsetHeight;
    // With nothing to draw in height, the other transitions are the wait; none at all is the end.
    if (!logs.getAnimations().some((a) => a instanceof CSSTransition && a.transitionProperty === 'height')) {
      void Promise.allSettled(logs.getAnimations({ subtree: true }).map((a) => a.finished)).then(() => done());
    }
    follow();
  });
  // A newer move already swapped the logs out and drew the card closed: nothing is left to hand over.
  if (!logs.isConnected) return undo;
  pin();

  // The handover: the peek is shown and the Panel laid over it, its top at the peek's, measured in fractions as a
  // whole-pixel offset would leave a step. The swap that removes the logs comes after.
  card.style.position = 'relative';
  peek.hidden = false;
  const top = peek.getBoundingClientRect().top - card.getBoundingClientRect().top - card.clientTop;
  logs.style.position = 'absolute';
  logs.style.insetInline = '0';
  logs.style.top = px(top);
  // The logs are hidden at once; the swap that removes them follows in the same task.
  logs.style.display = 'none';
  release();
  return undo;
}
