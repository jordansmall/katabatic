// PROTOTYPE — throwaway, never merge. Lives only on branch worktree-prototype-peek-fold.
// Question: how should an open Running card go back to its peek when its logs close (and, secondarily, how
// should the peek give way to the logs on open), so the card never collapses past its closed size and then jumps?
// Five close motions on the real Ledger (`/`), picked by `?variant=0|A|B|C|D` (kept in sessionStorage too, since
// the app's own links may drop the parameter):
//   0  Today: the logs draw up to nothing, then the peek snaps in.
//   A  Morph: in one stroke the logs shrink and fade out while the peek grows and fades in above them.
//   B  Two beats: the logs shrink to the peek's height as they fade, then the peek fades in in their place.
//   C  Tail: the logs shrink from the top, keeping their newest lines, dim to the peek's look, then become the peek.
//   D  Browser: the View Transitions API morphs the card's box and crossfades its old and new pictures.
// The switcher's "slow" multiplies every duration by 5 so the motion can be judged. Reduced motion skips it all.
// No production gating exists in this build, so the switcher is always drawn: the branch is the gate.

import { useEffect } from 'preact/hooks';

export type Variant = '0' | 'A' | 'B' | 'C' | 'D';
const VARIANTS: { key: Variant; name: string }[] = [
  { key: '0', name: 'Today' },
  { key: 'A', name: 'Morph' },
  { key: 'B', name: 'Two beats' },
  { key: 'C', name: 'Tail' },
  { key: 'D', name: 'Browser view transition' },
];

export const variant = (): Variant => {
  const asked = new URLSearchParams(location.search).get('variant') ?? sessionStorage.getItem('proto-variant');
  return VARIANTS.some((v) => v.key === asked) ? (asked as Variant) : 'A';
};
const slow = (): boolean => sessionStorage.getItem('proto-slow') === '1';
const reduced = (): boolean => matchMedia('(prefers-reduced-motion: reduce)').matches;
const ms = (base: number): number => base * (slow() ? 5 : 1);

const px = (n: number): string => `${n}px`;

/** The peek a card keeps hidden while its logs are open, shown and measured at its natural size. */
function showPeek(card: HTMLElement): { peek: HTMLElement; height: number } | null {
  const peek = card.querySelector<HTMLElement>(':scope > pre.peek');
  if (peek === null) return null;
  peek.hidden = false;
  return { peek, height: peek.getBoundingClientRect().height };
}

const run = (el: HTMLElement, frames: Keyframe[], duration: number, easing = 'ease-out', delay = 0): Animation =>
  el.animate(frames, { duration: ms(duration), easing, delay: ms(delay), fill: 'both' });

/** The logs' own box, less nothing: content height and the padding that would otherwise be left showing. */
function box(el: HTMLElement): { height: string; paddingBottom: string } {
  const style = getComputedStyle(el);
  return { height: style.height, paddingBottom: style.paddingBottom };
}

// Set by `protoClose` for D; the swap's draw resolves it, which lets the browser take the new picture.
let afterDraw: (() => void) | null = null;
export function protoAfterDraw(): void {
  afterDraw?.();
  afterDraw = null;
}

/** The close motion of the chosen variant; resolves when the page may swap the logs for the peek. */
export async function protoClose(logs: HTMLElement, shadeClose: (el: HTMLElement) => Promise<void>): Promise<void> {
  const v = variant();
  const card = logs.closest<HTMLElement>('section[data-part="running"] > ul > li');
  if (v === '0' || reduced() || card === null) return shadeClose(logs);
  const from = box(logs);

  if (v === 'A') {
    const shown = showPeek(card);
    const out = run(logs, [{ ...from, opacity: 1 }, { height: '0px', paddingBottom: '0px', opacity: 0 }], 220);
    logs.style.overflow = 'hidden';
    const grow = shown && run(shown.peek, [{ height: '0px', paddingBottom: '0px', opacity: 0 }, { height: px(shown.height - 12), opacity: 1 }], 220);
    await Promise.all([out.finished, grow?.finished]);
    grow?.cancel();
    return;
  }

  if (v === 'B') {
    const peek = card.querySelector<HTMLElement>(':scope > pre.peek');
    let target = 0;
    if (peek !== null) {
      peek.hidden = false;
      target = peek.getBoundingClientRect().height;
      peek.hidden = true;
    }
    logs.style.overflow = 'hidden';
    const shrink = run(logs, [{ ...from, opacity: 1 }, { height: px(Math.max(0, target - 12)), paddingBottom: '12px', opacity: 0 }], 220);
    await shrink.finished;
    logs.style.display = 'none';
    if (peek !== null) {
      peek.hidden = false;
      run(peek, [{ opacity: 0 }, { opacity: 1 }], 160).finished.then((a) => a.cancel());
    }
    return;
  }

  if (v === 'C') {
    const peek = card.querySelector<HTMLElement>(':scope > pre.peek');
    const scroller = logs.querySelector<HTMLElement>('pre[data-log], ol[data-readable]');
    // The peek's text box, measured before anything moves: the logs' text is drawn onto exactly this box.
    let target = 0;
    let peekPad = { left: 0, right: 0, bottom: 0 };
    if (peek !== null) {
      peek.hidden = false;
      const s = getComputedStyle(peek);
      target = peek.getBoundingClientRect().height;
      peekPad = { left: parseFloat(s.paddingLeft), right: parseFloat(s.paddingRight), bottom: parseFloat(s.paddingBottom) };
      peek.hidden = true;
    }
    logs.classList.add('proto-tail');
    const pin = (): void => {
      if (scroller !== null) scroller.scrollTop = scroller.scrollHeight;
    };
    pin();
    const tabs = logs.querySelector<HTMLElement>('.tabs');
    const tabsOut = tabs && run(tabs, [{ opacity: 1 }, { opacity: 0 }], 120, 'ease-in');
    const easing = 'cubic-bezier(0.3, 0, 0.2, 1)';
    // The section keeps its sides, so the log view's right edge (and the Close link) never moves; the log view's own
    // padding takes its text onto the peek's box, and its bottom ends at the section's bottom padding, as the peek's does.
    const sideways = getComputedStyle(logs);
    const sides = { left: parseFloat(sideways.paddingLeft), right: parseFloat(sideways.paddingRight) };
    if (scroller !== null) {
      // The peek has no scrollbar: it goes as the close starts, its width given to the padding so no line re-wraps.
      const s = getComputedStyle(scroller);
      const bar = scroller.offsetWidth - scroller.clientWidth - parseFloat(s.borderLeftWidth) - parseFloat(s.borderRightWidth);
      scroller.style.overflowY = 'hidden';
      scroller.style.paddingRight = px(parseFloat(s.paddingRight) + bar);
      pin();
    }
    const textIn =
      scroller &&
      run(
        scroller,
        [
          {},
          {
            paddingTop: '0px',
            paddingBottom: '0px',
            paddingLeft: px(Math.max(0, peekPad.left - sides.left)),
            paddingRight: px(Math.max(0, peekPad.right - sides.right)),
            borderWidth: '0px',
            borderColor: 'transparent',
            backgroundColor: 'transparent',
          },
        ],
        260,
        easing,
      );
    const shrink = run(
      logs,
      [
        { ...from, color: 'var(--text)', maskPosition: '0 100%' },
        { height: px(Math.max(0, target - peekPad.bottom)), paddingBottom: px(peekPad.bottom), color: 'var(--muted)', maskPosition: '0 0' },
      ],
      260,
      easing,
    );
    const pinning = (): void => {
      pin();
      if (shrink.playState === 'running') requestAnimationFrame(pinning);
    };
    pinning();
    await Promise.all([shrink.finished, textIn?.finished, tabsOut?.finished]);
    pin();
    if (peek !== null) {
      card.style.position = 'relative';
      peek.hidden = false;
      // Fractional, as offsetTop would round it to a whole pixel.
      const top = peek.getBoundingClientRect().top - card.getBoundingClientRect().top - card.clientTop;
      logs.style.position = 'absolute';
      logs.style.insetInline = '0';
      logs.style.top = `${top}px`;
      // What the two show at the handover, for the probe to compare.
      const lines = (el: Element | null): { text: string; left: number; bottom: number }[] => {
        if (el === null) return [];
        const box = peek.getBoundingClientRect();
        const range = document.createRange();
        range.selectNodeContents(el);
        return Array.from(range.getClientRects())
          .filter((r) => r.width > 0 && r.bottom > box.top + 1 && r.top < box.bottom - 1)
          .map((r) => ({ text: '', left: Math.round(r.left * 10) / 10, bottom: Math.round(r.bottom * 10) / 10 }));
      };
      const tail = (text: string): string => text.trimEnd().split('\n').slice(-3).join('\n');
      const same = scroller !== null && tail(scroller.textContent ?? '') === tail(peek.textContent ?? '');
      (window as unknown as { protoTail: unknown }).protoTail = { same, peek: lines(peek), logs: lines(scroller) };
      if (same) logs.style.display = 'none';
      else await Promise.all([run(logs, [{ opacity: 1 }, { opacity: 0 }], 120, 'linear').finished, run(peek, [{ opacity: 0 }, { opacity: 1 }], 120, 'linear').finished]);
      card.style.position = '';
    }
    return;
  }

  // D: the browser's own morph, over the card and everything below it that moves when it shrinks.
  if (!('startViewTransition' in document)) return shadeClose(logs);
  const named: HTMLElement[] = [];
  const name = (el: Element | null, n: string): void => {
    if (!(el instanceof HTMLElement)) return;
    el.style.viewTransitionName = n;
    named.push(el);
  };
  card.parentElement?.querySelectorAll(':scope > li').forEach((li, at) => name(li, li === card ? 'proto-card' : `proto-card-${at}`));
  name(document.querySelector('section[data-part="history"]'), 'proto-history');
  document.documentElement.classList.toggle('proto-slow', slow());
  await new Promise<void>((captured) => {
    const swapped = new Promise<void>((resolve) => (afterDraw = resolve));
    const transition = document.startViewTransition(() => {
      captured();
      return swapped;
    });
    void transition.finished.finally(() => named.forEach((el) => (el.style.viewTransitionName = '')));
  });
}

/** The height the logs' content wants, whatever the section's own animated height: their children's span. */
function spanOf(logs: HTMLElement): number {
  const rects = Array.from(logs.children, (child) => child.getBoundingClientRect());
  return rects.length === 0 ? 0 : Math.max(...rects.map((r) => r.bottom)) - Math.min(...rects.map((r) => r.top));
}
const wanted = (logs: HTMLElement): string => px(spanOf(logs));

function scrollbarWidth(): number {
  const probe = document.createElement('div');
  probe.style.cssText = 'position:absolute;visibility:hidden;overflow:scroll;width:100px;height:100px';
  document.body.append(probe);
  const width = probe.offsetWidth - probe.clientWidth;
  probe.remove();
  return width;
}

/** Moves the animation's end to the logs' content as their text loads under it, as today's shade's `follow` does. */
function follow(logs: HTMLElement, animation: Animation, frames: (height: string) => Keyframe[], measure = (): string => wanted(logs)): void {
  const growth = new MutationObserver(() => (animation.effect as KeyframeEffect).setKeyframes(frames(measure())));
  growth.observe(logs, { childList: true, characterData: true, subtree: true });
  void animation.finished.finally(() => growth.disconnect());
}

/** The open motion of the chosen variant, once the logs are on the page; today's draw-down is passed in. */
export function protoOpen(logs: HTMLElement, shadeOpen: (el: HTMLElement) => Promise<void>): void {
  const v = variant();
  const card = logs.closest<HTMLElement>('section[data-part="running"] > ul > li');
  if (v === '0' || v === 'D' || reduced() || card === null) {
    void shadeOpen(logs);
    return;
  }
  const peek = card.querySelector<HTMLElement>(':scope > pre.peek');
  logs.style.overflow = 'hidden';
  const release = (a: Animation): void => {
    a.cancel();
    logs.style.overflow = '';
  };

  if (v === 'A') {
    const shown = peek && showPeek(card);
    if (shown) run(shown.peek, [{ height: px(shown.height - 12), opacity: 1 }, { height: '0px', paddingBottom: '0px', opacity: 0 }], 220).finished.then((a) => {
      shown.peek.hidden = true;
      a.cancel();
    });
    const frames = (height: string): Keyframe[] => [{ height: '0px', paddingBottom: '0px', opacity: 0 }, { height, paddingBottom: '12px', opacity: 1 }];
    const grow = run(logs, frames(wanted(logs)), 220);
    follow(logs, grow, frames);
    void grow.finished.then(release);
    return;
  }

  // B and C: the logs take over from the peek's height, not from nothing.
  let start = 0;
  if (peek !== null) {
    peek.hidden = false;
    start = peek.getBoundingClientRect().height;
    peek.hidden = true;
  }
  const from = px(Math.max(0, start - 12));
  if (v === 'B') {
    const frames = (height: string): Keyframe[] => [{ height: from, paddingBottom: '12px', opacity: 0 }, { height, paddingBottom: '12px', opacity: 1 }];
    const floor = (): string => px(Math.max(parseFloat(from), spanOf(logs)));
    const grow = run(logs, frames(floor()), 220);
    follow(logs, grow, frames, floor);
    void grow.finished.then(release);
    return;
  }
  const scroller = logs.querySelector<HTMLElement>('pre[data-log], ol[data-readable]');
  logs.classList.add('proto-tail');
  const tabs = logs.querySelector<HTMLElement>('.tabs');
  if (tabs) void run(tabs, [{ opacity: 0 }, { opacity: 1 }], 160, 'ease-out', 140).finished.then((a) => a.cancel());
  // The reverse of the close: the logs' text starts on the peek's text box and grows out to the log view's own, with
  // the section's sides still, and the scrollbar held back until the log view is whole.
  const ps = peek === null ? null : getComputedStyle(peek);
  const ls = getComputedStyle(logs);
  const sides = { left: parseFloat(ls.paddingLeft), right: parseFloat(ls.paddingRight) };
  const fromHeight = parseFloat(from);
  // The log view's own top and bottom (padding and border) grow too, which no text change reports; the target counts
  // them at their final size, so the grow ends exactly where the log view will rest and the tabs are never cut off.
  const vertical = (el: HTMLElement): number => {
    const s = getComputedStyle(el);
    return parseFloat(s.paddingTop) + parseFloat(s.paddingBottom) + parseFloat(s.borderTopWidth) + parseFloat(s.borderBottomWidth);
  };
  let restVertical = 0;
  let textIn: Animation | null = null;
  if (scroller !== null && ps !== null) {
    const natural = getComputedStyle(scroller);
    restVertical = vertical(scroller);
    const bar = scrollbarWidth();
    scroller.style.overflowY = 'hidden';
    const start = {
      paddingTop: '0px',
      paddingBottom: '0px',
      paddingLeft: px(Math.max(0, parseFloat(ps.paddingLeft) - sides.left)),
      paddingRight: px(Math.max(0, parseFloat(ps.paddingRight) - sides.right)),
      borderWidth: '0px',
      borderColor: 'transparent',
      backgroundColor: 'transparent',
    };
    // The scrollbar's width is kept in the padding, so the text box is already the one it rests in beside the scrollbar.
    textIn = run(scroller, [start, { paddingRight: px(parseFloat(natural.paddingRight) + bar) }], 260, 'cubic-bezier(0.3, 0, 0.2, 1)');
    void textIn.finished.then((a) => {
      a.cancel();
      scroller.style.overflowY = '';
    });
  }
  const target = (): string => {
    const grown = textIn !== null && textIn.playState !== 'finished' && scroller !== null ? restVertical - vertical(scroller) : 0;
    // Never below where it starts: the logs can mount with only a loading line, before their text comes.
    return px(Math.max(fromHeight, spanOf(logs) + grown));
  };
  const frames = (height: string): Keyframe[] => [
    { height: from, paddingBottom: ps?.paddingBottom ?? '12px', color: 'var(--muted)', maskPosition: '0 0' },
    { height, paddingBottom: '12px', color: 'var(--text)', maskPosition: '0 100%' },
  ];
  const grow = run(logs, frames(target()), 260, 'cubic-bezier(0.3, 0, 0.2, 1)');
  follow(logs, grow, frames, target);
  const pin = (): void => {
    const s = scroller ?? logs.querySelector<HTMLElement>('pre[data-log], ol[data-readable]');
    if (s !== null) s.scrollTop = s.scrollHeight;
    if (grow.playState === 'running') requestAnimationFrame(pin);
  };
  pin();
  void grow.finished.then((a) => {
    logs.classList.remove('proto-tail');
    release(a);
  });
}

function go(key: Variant): void {
  sessionStorage.setItem('proto-variant', key);
  const url = new URL(location.href);
  url.searchParams.set('variant', key);
  location.replace(url);
}

export function PrototypeSwitcher() {
  const current = variant();
  const at = VARIANTS.findIndex((v) => v.key === current);
  const step = (by: number) => go(VARIANTS[(at + by + VARIANTS.length) % VARIANTS.length]!.key);
  const toggleSlow = () => {
    sessionStorage.setItem('proto-slow', slow() ? '0' : '1');
    location.replace(location.href);
  };
  useEffect(() => {
    sessionStorage.setItem('proto-variant', current);
    document.documentElement.classList.toggle('proto-slow', slow());
    const onKey = (event: KeyboardEvent) => {
      if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      const target = event.target as HTMLElement | null;
      if (target?.closest('input, textarea, select, [contenteditable], [data-readable], [data-log]')) return;
      if (event.key === 'ArrowLeft') step(-1);
      if (event.key === 'ArrowRight') step(1);
      if (event.key === 's') toggleSlow();
    };
    addEventListener('keydown', onKey);
    return () => removeEventListener('keydown', onKey);
  });
  return (
    <div class="proto-switcher" role="group" aria-label="Prototype variant">
      <button type="button" onClick={() => step(-1)} aria-label="Previous variant">
        ‹
      </button>
      <span>
        {current} <small>({VARIANTS[at]!.name})</small>
      </span>
      <button type="button" onClick={() => step(1)} aria-label="Next variant">
        ›
      </button>
      <button type="button" class="proto-slow-toggle" aria-pressed={slow()} onClick={toggleSlow} title="Slow motion ×5 (s)">
        {slow() ? '×5' : '×1'}
      </button>
      {reduced() && <small>reduced motion is on: every variant swaps instantly</small>}
    </div>
  );
}
