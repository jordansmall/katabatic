import { shadeClose, shadeOpen, unstyle } from './shade.ts';

const noop = (): void => {};

const px = (n: number): string => `${n}px`;

/**
 * The one open or close in motion on a card. A newer motion on the same logs takes it over, and only the
 * motion that is still `owner` tidies up. A close is `moving`, when `reverseClose` can run it backwards,
 * until its logs land on the peek, and then in `handover`.
 */
interface Motion {
  kind: 'open' | 'close';
  logs: HTMLElement;
  phase: 'moving' | 'handover';
  undone: boolean;
  // What `foldClose` resolved the close with, for a repeat of the close to wait on.
  result?: Promise<() => void>;
  // Starts a moving close backwards in place, and settles when the card is back as it was before the close.
  reverse?: () => Promise<void>;
  // Ends the crossfade of a close in its handover early.
  interrupt?: () => void;
}
let owner: Motion | null = null;

/**
 * Runs the moving close backwards from where it is, so the card grows back to open with no jump, and the
 * close resolves undone. A close crossfading over the peek is ended there, and its logs open again from
 * the peek. Otherwise it does nothing, which leaves the card to the undo the close returned.
 */
export function reverseClose(): void {
  const motion = owner;
  if (motion?.kind !== 'close' || motion.undone || !motion.logs.isConnected) return;
  if (motion.phase === 'handover') {
    if (motion.interrupt === undefined) return;
    motion.undone = true;
    motion.interrupt();
    return;
  }
  if (motion.reverse === undefined) return;
  motion.undone = true;
  void motion.reverse();
}

const lastThree = (text: string): string => text.trimEnd().split('\n').slice(-3).map((line) => line.trimEnd()).join('\n');

export const sameLastLines = (logs: string, peek: string): boolean => lastThree(logs) === lastThree(peek);

/**
 * Opens the logs of a Running card out of its peek, the reverse of `foldClose`. The starts are set with
 * transitions off and then removed, so the stylesheet's `[data-grow]` transitions draw to the resting
 * styles. `resume` names the starts when a close taken back left the card away from its peek.
 */
export async function foldOpen(logs: HTMLElement, resume?: Array<[HTMLElement, string, string]>): Promise<void> {
  const card = logs.parentElement;
  const peek = card?.closest('section[data-part="running"]') ? card.querySelector<HTMLElement>(':scope > pre.peek') : null;
  if (peek === null) return shadeOpen(logs);

  const mine: Motion = { kind: 'open', logs, phase: 'moving', undone: false };
  owner = mine;

  // A tab or view switch under the grow replaces the log view, so the grow looks it up again, not holds it.
  const scrollerOf = (): HTMLElement | null => logs.querySelector<HTMLElement>('pre[data-log], ol[data-readable]');
  const scroller = scrollerOf();
  const tabs = logs.querySelector<HTMLElement>('.tabs');
  // The Readable tab's entries colour themselves, so they start muted, as the peek is, and are drawn to their own.
  const entriesOf = (): HTMLElement[] => Array.from(logs.querySelectorAll<HTMLElement>('ol[data-readable] > li[data-kind]'));
  const entries = entriesOf();
  const parts = [logs, scroller, tabs, ...entries].filter((el): el is HTMLElement => el !== null);
  const pin = (): void => {
    const current = scrollerOf();
    if (current !== null) current.scrollTop = current.scrollHeight;
  };

  const { height: peekHeight, padding: peekPadding, muted } = measurePeek(peek);
  const panel = getComputedStyle(logs);
  const panelSides = { left: parseFloat(panel.paddingLeft), right: parseFloat(panel.paddingRight) };
  // The scrollbar the log view will keep, forced on to be measured: it may not overflow yet, its text still to come.
  let bar = 0;
  let restRight = 0;
  if (scroller !== null) {
    scroller.style.overflowY = 'scroll';
    const box = getComputedStyle(scroller);
    bar = scroller.offsetWidth - scroller.clientWidth - parseFloat(box.borderLeftWidth) - parseFloat(box.borderRightWidth);
    restRight = parseFloat(box.paddingRight);
    scroller.style.overflowY = 'hidden';
  }

  const resumeHeight = resume?.find(([el, name]) => el === logs && name === 'height')?.[2];
  const from = resumeHeight === undefined ? Math.max(0, peekHeight - peekPadding.bottom) : parseFloat(resumeHeight);

  const starts: Array<[HTMLElement, Record<string, string>]> = [
    [logs, { 'padding-bottom': px(peekPadding.bottom), color: muted, 'mask-position': '0 0', '-webkit-mask-position': '0 0' }],
  ];
  if (tabs !== null) starts.push([tabs, { opacity: '0' }]);
  for (const entry of entries) starts.push([entry, { color: muted }]);
  if (scroller !== null) {
    starts.push([
      scroller,
      {
        'padding-left': px(Math.max(0, peekPadding.left - panelSides.left)),
        'padding-right': px(Math.max(0, peekPadding.right - panelSides.right)),
        'padding-top': '0px',
        'padding-bottom': '0px',
        'border-width': '0px',
        'border-color': 'transparent',
        'background-color': 'transparent',
      },
    ]);
  }
  if (resume !== undefined) {
    starts.length = 0;
    // The height is set as every open's is, at `from`, and is not removed with the rest: auto is nothing to draw from.
    for (const [el, name, value] of resume.filter(([, name]) => name !== 'height')) {
      const found = starts.find(([held]) => held === el);
      if (found) found[1][name] = value;
      else starts.push([el, { [name]: value }]);
    }
  }
  const tidy = (): void => {
    if (owner === mine) owner = null;
    logs.removeAttribute('data-grow');
    // `target` pads whichever view is current, which a tab switch under the grow may have brought in.
    for (const el of [...parts, scrollerOf()]) if (el !== null) unstyle(el);
  };

  // The start is laid out with transitions off, so it is drawn from, not to.
  for (const el of parts) el.style.transition = 'none';
  logs.setAttribute('data-grow', '');
  logs.style.height = px(from);
  for (const [el, props] of starts) for (const [name, value] of Object.entries(props)) el.style.setProperty(name, value);
  pin();
  void logs.offsetHeight;
  for (const el of parts) el.style.transition = '';
  const seconds = parseFloat(getComputedStyle(logs).transitionDuration);
  if (!(seconds > 0)) {
    tidy();
    return shadeOpen(logs);
  }

  // The log view's height at rest, from a hidden copy laid out with its resting padding and border: they grow during
  // the open, and with them the text box its lines wrap in, so the live view's own height is not its resting one.
  // It rests with a scrollbar only if it overflows, and then its text box is the narrower one. The copy's own mutations
  // are dropped from `growth`, so measuring does not wake it.
  const restHeight = (live: HTMLElement): { height: number; scrollbar: boolean } => {
    const copy = live.cloneNode(true) as HTMLElement;
    unstyle(copy);
    Object.assign(copy.style, {
      position: 'absolute',
      visibility: 'hidden',
      transition: 'none',
      overflowY: 'hidden',
    });
    logs.append(copy);
    const layOut = (right: number): number => {
      copy.style.paddingRight = px(right);
      // Its width is the live view's border box, whatever the box sizing, as the 70vh cap follows the sizing too.
      const box = getComputedStyle(copy);
      const sides = parseFloat(box.paddingLeft) + right + parseFloat(box.borderLeftWidth) + parseFloat(box.borderRightWidth);
      copy.style.width = px(live.getBoundingClientRect().width - (box.boxSizing === 'border-box' ? 0 : sides));
      return copy.getBoundingClientRect().height;
    };
    let height = layOut(restRight + bar);
    const scrollbar = copy.scrollHeight > copy.clientHeight;
    if (!scrollbar) height = layOut(restRight);
    copy.remove();
    growth.takeRecords();
    return { height, scrollbar };
  };
  // Where the Panel will rest, not where it is. Never under the start, as the logs can mount with only a loading line.
  const target = (): number => {
    const rects = Array.from(logs.children, (child) => child.getBoundingClientRect());
    const span = rects.length === 0 ? 0 : Math.max(...rects.map((r) => r.bottom)) - Math.min(...rects.map((r) => r.top));
    const live = scrollerOf();
    if (live === null) return Math.max(from, span);
    const rest = restHeight(live);
    // Hidden overflow takes no width, so the padding holds the share of a scrollbar it will keep, and no line re-wraps.
    live.style.paddingRight = px(restRight + (rest.scrollbar ? bar : 0));
    return Math.max(from, span - live.getBoundingClientRect().height + rest.height);
  };
  // Text arriving under the grow moves the target.
  const seen = new Set(entries);
  const growth = new MutationObserver(() => {
    // A close that came meanwhile holds the height it froze.
    if (!logs.hasAttribute('data-grow')) return;
    logs.style.height = px(target());
    // Entries that arrive under the grow start muted too, laid out so with no transition, then drawn to their own.
    for (const entry of entriesOf()) {
      if (seen.has(entry)) continue;
      seen.add(entry);
      entry.style.transition = 'none';
      entry.style.color = muted;
      void entry.offsetHeight;
      unstyle(entry);
    }
  });
  // The log view's scroll height changes as its padding moves, so the newest lines are held in view on every frame.
  let frame = 0;
  const follow = (): void => {
    if (!logs.hasAttribute('data-grow')) return;
    pin();
    frame = requestAnimationFrame(follow);
  };

  for (const [el, props] of starts) for (const name of Object.keys(props)) el.style.removeProperty(name);
  logs.style.height = px(target());
  growth.observe(logs, { childList: true, characterData: true, subtree: true });
  follow();
  await transitionsEnd(logs, seconds);
  growth.disconnect();
  cancelAnimationFrame(frame);
  // A close that came meanwhile took the Panel over, and tidies it itself.
  if (!logs.isConnected || owner !== mine) return;
  tidy();
  pin();
}

/**
 * Resolves once every CSS transition under `root` has finished, a close's after a freeze too, or at a ceiling from
 * `seconds`, so a transition that never ends cannot hold the tidying.
 */
async function transitionsEnd(root: HTMLElement, seconds: number): Promise<void> {
  let ceiling: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<void>((resolve) => {
    ceiling = setTimeout(resolve, 2 * seconds * 1000 + 500);
  });
  const ended = (async () => {
    // A retargeted height cancels the transition it replaces and starts another, so the list is read again until empty.
    for (;;) {
      const running = root.getAnimations({ subtree: true }).filter((a) => a instanceof CSSTransition);
      if (running.length === 0) return;
      await Promise.allSettled(running.map((a) => a.finished));
    }
  })();
  await Promise.race([ended, late]);
  clearTimeout(ceiling);
}

/** Each running transition of `own` under `root` with its start value, to set back to run it backwards. */
function startsOf(root: HTMLElement, own: Set<HTMLElement | null>): Array<[HTMLElement, string, string]> {
  const starts: Array<[HTMLElement, string, string]> = [];
  for (const a of root.getAnimations({ subtree: true })) {
    if (!(a instanceof CSSTransition) || !(a.effect instanceof KeyframeEffect) || !(a.effect.target instanceof HTMLElement) || !own.has(a.effect.target)) continue;
    const value = a.effect.getKeyframes()[0]?.[camel(a.transitionProperty)];
    if (typeof value === 'string') starts.push([a.effect.target, a.transitionProperty, value]);
  }
  return starts;
}

const camel = (property: string): string => property.replace(/^-/, '').replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());

/** The peek's text box, measured unhidden (a peek is hidden while its logs are open, and a hidden one has no box). */
function measurePeek(peek: HTMLElement): { height: number; padding: { left: number; right: number; bottom: number }; muted: string } {
  const was = peek.hidden;
  peek.hidden = false;
  const style = getComputedStyle(peek);
  const box = {
    height: peek.getBoundingClientRect().height,
    padding: { left: parseFloat(style.paddingLeft), right: parseFloat(style.paddingRight), bottom: parseFloat(style.paddingBottom) },
    muted: style.color,
  };
  peek.hidden = was;
  return box;
}

/**
 * Draws the open logs of a Running card down into its peek, so the card never dips under its closed size.
 * Resolves when the logs can be swapped for the peek, with the undo of what was done to the page.
 */
export function foldClose(logs: HTMLElement): Promise<() => void> {
  const running = logs.hasAttribute('data-fold') && owner?.kind === 'close' && owner.logs === logs ? owner : null;
  // A repeat of the close waits on the one under way. One taken back closes again from where it is.
  if (running?.result !== undefined && !running.undone) return running.result.then(() => noop);
  const before = owner;
  const result = close(logs, running !== null);
  if (owner !== before && owner?.kind === 'close' && owner.logs === logs) owner.result = result;
  return result;
}

async function close(logs: HTMLElement, restarting: boolean): Promise<() => void> {
  const card = logs.parentElement;
  const peek = card?.closest('section[data-part="running"]') ? card.querySelector<HTMLElement>(':scope > pre.peek') : null;
  if (card === null || peek === null) {
    await shadeClose(logs);
    return noop;
  }
  const growing = logs.hasAttribute('data-grow');
  // An inline style also marks a Panel still drawing open by `shadeOpen`, which is swapped undrawn, as shadeClose does.
  // One drawing open by `foldOpen` is frozen where it is.
  if (!restarting && (logs.hasAttribute('data-fold') || (!growing && logs.hasAttribute('style')))) return noop;
  if (growing || restarting) freeze(logs);
  const me: Motion = { kind: 'close', logs, phase: 'moving', undone: false };
  owner = me;

  const scroller = logs.querySelector<HTMLElement>('pre[data-log], ol[data-readable]');
  const tabs = logs.querySelector<HTMLElement>('.tabs');
  // Only a frozen open leaves a colour inline on them.
  const entries = Array.from(logs.querySelectorAll<HTMLElement>('ol[data-readable] > li[data-kind]'));
  const scrolledTo = scroller?.scrollTop ?? 0;
  const release = (): void => {
    card.style.position = '';
    if (card.style.length === 0) unstyle(card);
  };
  const pin = (): void => {
    if (scroller !== null) scroller.scrollTop = scroller.scrollHeight;
  };
  const undo = (): void => {
    if (owner === me) owner = null;
    logs.removeAttribute('data-fold');
    peek.removeAttribute('data-fold');
    unstyle(peek);
    for (const el of [logs, scroller, tabs, ...entries]) if (el) unstyle(el);
    release();
    // As the page now draws it: a newer move may have closed the card, which brings its peek back.
    peek.hidden = card.querySelector(':scope > section[data-part="open-child"]') !== null;
    if (scroller !== null) scroller.scrollTop = scrolledTo;
  };

  // Measured before anything moves: the log view's text is drawn onto exactly the peek's text box.
  const { height: target, padding: peekPadding, muted } = measurePeek(peek);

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
  // Its held colour was the start; with it off, the stylesheet's `[data-fold]` rule draws the entries to muted.
  for (const entry of entries) entry.style.removeProperty('color');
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
  // Taken now, as a transition that has ended (the tabs' fade) is no longer listed to be run backwards.
  const starts = startsOf(logs, new Set([logs, scroller, tabs, ...entries]));
  let reversal: Promise<void> | undefined;
  me.reverse = () => {
    // Each value is set back to where it started, so the transitions it replaces turn round from where they are.
    // Not CSSTransition.reverse() with commitStyles, which leaves the end value inline and snaps a frame.
    for (const [el, name, value] of starts) el.style.setProperty(name, value);
    reversal = transitionsEnd(logs, seconds);
    return reversal;
  };
  // With nothing to draw in height, the other transitions are the wait; none at all is the end.
  const others = logs.getAnimations().some((a) => a instanceof CSSTransition && a.transitionProperty === 'height')
    ? undefined
    : Promise.allSettled(logs.getAnimations({ subtree: true }).map((a) => a.finished));
  const waited = transitioned(logs, 'height', seconds, others);
  follow();
  await waited;
  // Taken back: the height's turning round ended this wait, the rest of the motion is still on its way back.
  if (owner === me && me.undone) await reversal;
  cancelAnimationFrame(frame);
  // A newer move already swapped the logs out and drew the card closed: nothing is left to hand over.
  if (!logs.isConnected) return undo;
  // Closed again from where this one was turning round: that close tidies up.
  if (owner !== me) return noop;
  if (me.undone) {
    undo();
    // Back where it started, which was not the open's rest: the open goes on from there, not jumping to its end.
    if (growing || restarting) void foldOpen(logs, starts);
    return noop;
  }
  me.phase = 'handover';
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
  if (!sameLastLines(scroller?.textContent ?? logs.textContent ?? '', peek.textContent ?? '')) {
    const stopped = new Promise<void>((resolve) => {
      me.interrupt = resolve;
    });
    await crossfade(logs, peek, stopped);
    me.interrupt = undefined;
    // Taken back over the peek: tidied as if never closed, and the logs open again from the peek.
    if (me.undone) {
      undo();
      void foldOpen(logs);
      return noop;
    }
  }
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
async function crossfade(logs: HTMLElement, peek: HTMLElement, stopped: Promise<void>): Promise<void> {
  // Out of the transition's reach while it is set to nothing, or the peek would fade out before it fades in.
  peek.style.opacity = '0';
  void peek.offsetHeight;
  peek.setAttribute('data-fold', '');
  const seconds = parseFloat(getComputedStyle(peek).transitionDuration);
  if (!(seconds > 0)) return;
  const faded = transitioned(peek, 'opacity', seconds, stopped);
  // Both start from what they show now, so the transitions have a before to run from.
  void peek.offsetHeight;
  peek.style.opacity = '1';
  logs.style.opacity = '0';
  await faded;
}

/**
 * Takes a Panel over from the open still drawing it: every moving value is held inline where it is this frame, the
 * transitions are stopped, and `data-grow` goes, which is what keeps the open from tidying the Panel mid-close.
 */
function freeze(logs: HTMLElement): void {
  // Read first: `commitStyles` leaves a transition's end value inline, so values are set by hand after the cancel.
  const held: Array<[HTMLElement, string, string]> = [];
  for (const a of logs.getAnimations({ subtree: true })) {
    const target = a instanceof CSSTransition && a.effect instanceof KeyframeEffect ? a.effect.target : null;
    if (a instanceof CSSTransition && target instanceof HTMLElement) {
      held.push([target, a.transitionProperty, getComputedStyle(target).getPropertyValue(a.transitionProperty)]);
    }
    a.cancel();
  }
  // Laid out with transitions off, or setting a value starts a transition from the end the cancel left behind.
  const els = new Set(held.map(([el]) => el));
  for (const el of els) el.style.transition = 'none';
  logs.removeAttribute('data-grow');
  for (const [el, name, value] of held) el.style.setProperty(name, value);
  void logs.offsetHeight;
  for (const el of els) el.style.transition = '';
  // The cancelled transitions tell of it on the next frame, when the close's own wait is listening: those events are
  // not the close's, and are dropped, up to the frame's animation callbacks.
  const stale = (event: Event): void => event.stopImmediatePropagation();
  logs.addEventListener('transitioncancel', stale, true);
  requestAnimationFrame(() => logs.removeEventListener('transitioncancel', stale, true));
}
