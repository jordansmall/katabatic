// The server renders everything; this only re-fetches the page and swaps in the parts that
// changed, follows the open Child's log, and ticks the elapsed times between refreshes.
const LOG = '[data-part="open-child"] pre[data-log]';
const READABLE = '[data-part="open-child"] ol[data-readable]';
let latest = 0;
let applied = 0; // the last refresh to begin swapping: a deferred swap lands only if it is still that one
let inflight = null;
let openFor = location.search; // the query the page on screen was rendered for; a changed one is a new view
// Off until the first refresh to land has swapped: a page that has just loaded, or was loaded
// in a hidden tab and is first shown, does not fade in what changed since the server rendered it.
let fading = false;

// The parts swapped one by one; the Open Child section sits inside Running, History or the
// drill-in's Child facts. A part may match several times (the Projects page's cards): skeleton()
// marks every match, so unequal counts differ and swap the whole body, and parts are otherwise
// paired by position.
const PARTS = [
  '[data-part="status-age"]',
  '[data-part="headline"]',
  '[data-part="slots"]',
  '[data-part="projects"]',
  '[data-part="last-24-hours"]',
  '[data-part="running"]',
  '[data-part="history"]',
  '[data-part="child"]',
  'article.project',
  '[data-part="events"]',
];
const BARS = 'section[data-part="last-24-hours"] li';
// Escape's data-dismissed and a fade's data-fade are client-only (refresh() carries the first
// across a swap), so they are ignored when comparing a part with the server's: a refresh landing
// mid-fade must not see the card as changed. A leaving card's data-fade="out" is kept on purpose:
// a part holding one differs from the server's, so reconcile and swapPart get to drop it. A
// dialog's `open` is the reader's doing, as swap() keeps the one they have open.
const plain = (el) =>
  el.outerHTML
    .replaceAll(' data-dismissed=""', '')
    .replaceAll(' data-fade="in"', '')
    .replace(/(<dialog\b[^>]*?) open=""/g, '$1');

// The raw `open=` segment of a query, or undefined: the server never percent-decodes, so
// segments are compared as written.
const openSegment = (search) => search.slice(1).split('&').find((s) => s.startsWith('open='));

const SECTION = 'section[data-part="open-child"]';

// A shade's inline style is only for its duration: refresh() compares outerHTML, so a leftover
// one would make the part swap on every tick, and a re-inserted part would keep a stuck height.
function settle() {
  for (const el of document.querySelectorAll(SECTION + '[style]')) unstyle(el);
}

// Observed in Chromium: after a script sets an inline style, a bare removeAttribute leaves `style=""`
// behind (a markup diff for plain()). Reading the attribute first makes the removal stick.
function unstyle(el) {
  el.getAttribute('style');
  el.removeAttribute('style');
}

// Draw `el` from one height to another with the stylesheet's height transition, then drop the
// inline style. Resolves once settled. Reduced motion zeroes the duration there, so nothing runs.
function draw(el, from, to) {
  return new Promise((resolve) => {
    if (parseFloat(getComputedStyle(el).transitionDuration) === 0) return resolve();
    const done = (event) => {
      if (event.target !== el || (event.propertyName && event.propertyName !== 'height')) return;
      el.removeEventListener('transitionend', done);
      el.removeEventListener('transitioncancel', done);
      unstyle(el);
      resolve();
    };
    el.addEventListener('transitionend', done);
    el.addEventListener('transitioncancel', done);
    el.style.height = from;
    el.style.overflow = 'hidden';
    void el.offsetHeight; // the starting height must be rendered, or there is nothing to transition from
    el.style.height = to;
  });
}

// Close draws the log view back up before the swap removes it. The timer is a ceiling, generous over the
// stylesheet's transition so a loaded box's transitionend still wins, as a section that never fires it
// must not hang the click; the swap then removes it as it is. A shade still drawing down is not
// reversed: its own listener would unstyle this one midway.
function shadeClose(el) {
  const { height, transitionDuration } = getComputedStyle(el);
  if (el.hasAttribute('style') || !(parseFloat(height) > 0)) return;
  const ceiling = 2 * parseFloat(transitionDuration) * 1000 + 100;
  return Promise.race([draw(el, height, '0px'), new Promise((resolve) => setTimeout(resolve, ceiling))]);
}

// The log view draws down from the top of its card to the size it already has, under shadeClose's ceiling.
function shadeOpen(el) {
  const { height, transitionDuration } = getComputedStyle(el);
  if (!(parseFloat(height) > 0)) return;
  const ceiling = 2 * parseFloat(transitionDuration) * 1000 + 100;
  return Promise.race([draw(el, '0px', height), new Promise((resolve) => setTimeout(resolve, ceiling))]);
}

// The body's HTML with each part replaced by a marker, so a part on one side only still
// differs. Equal skeletons mean only the parts can differ; otherwise the whole body swaps.
function skeleton(doc) {
  const clone = doc.body.cloneNode(true);
  // An open <details> (the Look menu, an event row) is the reader's doing: counting `open`
  // would force a whole swap, shutting it every refresh.
  for (const open of clone.querySelectorAll('details[open]')) open.removeAttribute('open');
  for (const part of PARTS) for (const el of clone.querySelectorAll(part)) el.replaceWith(new Comment(part));
  return clone.innerHTML;
}

// Each disclosure under `root` with the key that finds it again after a swap. The Look menu is
// matched by its `data-part` hook: its parent's text holds the ticking status age. Rows carry no
// ids, so the others are matched by their parent's text (stable while the row is unchanged) and
// their place among the ones sharing it.
function keyed(root) {
  const seen = new Map();
  return [...root.querySelectorAll('details')].map((d) => {
    const part = d.dataset.part;
    if (part !== undefined) return [d, 'part\0' + part];
    const text = d.parentElement.textContent;
    const n = seen.get(text) || 0;
    seen.set(text, n + 1);
    return [d, 'text\0' + n + '\0' + text];
  });
}

// Open the disclosures under `fresh` that the reader has open under `old`.
function carryOpen(old, fresh) {
  const match = new Map(keyed(fresh).map(([d, key]) => [key, d]));
  for (const [d, key] of keyed(old)) if (d.open) match.get(key)?.setAttribute('open', '');
}

// A length being typed into a Project's pause form survives the swap, as does its focus. The
// forms carry no ids, so an input is matched by its Project and its place among that Project's.
function lengthInputs() {
  const seen = new Map();
  return [...document.querySelectorAll('input[name="length"]')].map((input) => {
    const project = input.form?.querySelector('input[name="project"]')?.value ?? '';
    const n = seen.get(project) || 0;
    seen.set(project, n + 1);
    return { input, project, n };
  });
}

function lengthsTyped() {
  return lengthInputs()
    .map(({ input, project, n }) => ({ project, n, value: input.value, focused: input === document.activeElement }))
    .filter((typed) => typed.value !== '' || typed.focused);
}

function carryLengths(typed) {
  for (const { input, project, n } of lengthInputs()) {
    const was = typed.find((t) => t.project === project && t.n === n);
    if (!was) continue;
    input.value = was.value;
    if (was.focused && input !== document.activeElement) input.focus({ preventScroll: true });
  }
}

const replace = (o, f) => (o === document.body ? o.replaceChildren(...f.childNodes) : o.replaceWith(f));

// Whether `fresh` sits under `freshRoot` exactly as `old` sits under `oldRoot`.
function sameChain(old, fresh, oldRoot, freshRoot) {
  let o = old;
  let f = fresh;
  while (o !== oldRoot) {
    if (!f || f === freshRoot || o.tagName !== f.tagName) return false;
    o = o.parentNode;
    f = f.parentNode;
  }
  return f === freshRoot;
}

// Swap in the fresh part around `old`, keeping it and its ancestors up to `root` attached:
// detaching a node collapses a selection inside it and resets its scroll. Each ancestor
// keeps its place and takes the fresh one's attributes and siblings (the body's stay).
function graft(old, fresh, root) {
  let o = old;
  let f = fresh;
  while (o !== root) {
    const kids = [...f.parentNode.childNodes];
    const at = kids.indexOf(f);
    for (const node of [...o.parentNode.childNodes]) if (node !== o) node.remove();
    o.before(...kids.slice(0, at));
    o.after(...kids.slice(at + 1));
    o = o.parentNode;
    f = f.parentNode;
    if (o === document.body) break;
    for (const { name } of [...o.attributes]) if (!f.hasAttribute(name)) o.removeAttribute(name);
    for (const { name, value } of [...f.attributes]) o.setAttribute(name, value);
  }
}

// Swap `f` in for `o`. `log` holds the open log's old and fresh elements when it is being kept:
// the log stays attached when it can (graft), else it is detached and put into `f`, which sets
// `log.detached`. Returns the node now standing where `o` was.
function swap(o, f, log) {
  const holds = log && o.contains(log.old);
  // An open modal stays attached, as replacing it would shut it and lose the focus inside it.
  const modal = o.querySelector('dialog:modal');
  const twin = modal && [...f.querySelectorAll('dialog')].find((d) => d.id === modal.id);
  if (twin && sameChain(modal, twin, o, f)) {
    graft(modal, twin, o);
    if (holds) {
      log.fresh.replaceWith(log.old);
      log.detached = true;
    }
    return o;
  }
  // Keep the log follow() has grown, not the server's tail.
  if (holds && sameChain(log.old, log.fresh, o, f)) {
    graft(log.old, log.fresh, o);
    return o;
  }
  replace(o, f);
  if (holds) {
    // The log's new place is nested differently, or in another part, so it must be detached.
    // That resets its scroll and clears a selection in it.
    log.fresh.replaceWith(log.old);
    log.detached = true;
  }
  return f;
}

// Fade `node`, which is on the page, in. The mark is dropped once the fade ends, or at once when
// nothing animates (reduced motion) or the animation is cancelled by a swap. A fade-in cut short
// by a fade-out leaves that mark alone.
function fadeIn(node) {
  node.setAttribute('data-fade', 'in');
  const done = () => {
    if (node.dataset.fade === 'in') node.removeAttribute('data-fade');
  };
  const running = node.getAnimations().filter((a) => a.animationName === 'fade-in');
  Promise.all(running.map((a) => a.finished)).then(done, done);
}

// Fade `node`, a card a refresh drops, out, and remove it once the fade ends or is cancelled. It
// stays in its place meanwhile, so the cards below close up only when it goes. With nothing
// animating (reduced motion) it is removed at once. `then` runs after the removal, synchronously
// when nothing animates.
function fadeOut(node, then) {
  node.setAttribute('data-fade', 'out');
  const running = node.getAnimations().filter((a) => a.animationName === 'fade-out');
  const done = () => {
    node.remove();
    refocus();
    then?.();
  };
  if (running.length === 0) done();
  else Promise.all(running.map((a) => a.finished)).then(done, done);
}

const leaving = (node) => node.dataset.fade === 'out';

// The link keyboard focus goes back to once a swap or a leaving card's removal has dropped it.
// Those can land after refresh() returns, so the target outlives it until it is found or the
// next refresh starts.
let refocusTo = null; // { href, nth } or null
// Parts are swapped in turn, so one landing mid-loop would see focus on a card a later part is
// still to fade out and call it safe. refresh() refocuses once the loop is done.
let swapping = false;

// The first refresh adds `tz` to every link, so the one that had focus is matched without it.
const bare = (h) => {
  const [path, query = ''] = h.split('?');
  const rest = query.split('&').filter((s) => s && !s.startsWith('tz='));
  return rest.length ? path + '?' + rest.join('&') : path;
};

// A card fading out is as good as gone: its links neither count nor take focus.
const settled = (href) =>
  [...document.querySelectorAll('a[href]')]
    .filter((a) => bare(a.getAttribute('href')) === bare(href) && !a.closest('[data-fade="out"]'));

// Note the focused link. `nth` says which of the links sharing its href had focus (Running and
// History can both link one `?open=`).
function hold() {
  const active = document.activeElement;
  const href = active && active.getAttribute && active.getAttribute('href');
  if (href) refocusTo = { href, nth: settled(href).indexOf(active) };
}

// Put focus back on the held link if a swap or removal dropped it. With no such link yet the
// target stays pending.
function refocus() {
  if (!refocusTo || swapping) return;
  const active = document.activeElement;
  if (active && active !== document.body && active.isConnected && !active.closest('[data-fade="out"]')) {
    refocusTo = null;
    return;
  }
  const links = settled(refocusTo.href);
  const same = links[refocusTo.nth] || links[0];
  if (!same) return;
  refocusTo = null;
  same.focus({ preventScroll: true });
}

// Nested lists are picked up too: this holds only while no keyed card itself holds a keyed list.
const keyedLists = (root) => [...root.querySelectorAll('ul, ol')].filter((l) => l.querySelector(':scope > [data-key]'));

// Bring the keyed lists of `o` up to those of `f` child by child: an unchanged child is left
// alone (keeping its focus and selection), a changed one is swapped in place, a new one is
// inserted where the server puts it, a missing one is removed. A list may hold unkeyed children
// (event rows, a card without an id): one is reused only when identical, else replaced. A missing
// keyed one fades out first, where it stands (see fadeOut), and is not matched again meanwhile.
// Returns false, touching nothing, when the part must swap whole: its markup outside the keyed
// children differs, or the kept log sits in a child the fresh log's child here does not match.
// A log whose child has left this part (a Running Child that ended) moves out to its new place.
function reconcile(o, f, log) {
  const ours = keyedLists(o);
  const theirs = keyedLists(f);
  if (ours.length === 0 || ours.length !== theirs.length) return false;
  const bare = (root) => {
    const clone = root.cloneNode(true);
    for (const list of keyedLists(clone)) {
      list.replaceChildren();
      for (const { name } of [...list.attributes]) list.removeAttribute(name);
    }
    return clone.outerHTML;
  };
  if (bare(o) !== bare(f)) return false;
  const plans = ours.map((list, i) => {
    const byKey = new Map();
    const unkeyed = [];
    for (const child of list.children) {
      if (leaving(child)) continue;
      const key = child.dataset.key;
      if (key === undefined) unkeyed.push(child);
      else byKey.set(key, [...(byKey.get(key) || []), child]);
    }
    const matches = [...theirs[i].children].map((child) => {
      const key = child.dataset.key;
      if (key !== undefined) return [child, byKey.get(key)?.shift()];
      const at = unkeyed.findIndex((u) => plain(u) === plain(child));
      return [child, at < 0 ? undefined : unkeyed.splice(at, 1)[0]];
    });
    return { list, fresh: theirs[i], matches };
  });
  if (log) {
    const matches = plans.flatMap((plan) => plan.matches);
    const oldHolder = plans.flatMap(({ list }) => [...list.children]).find((c) => c.contains(log.old));
    const freshHolder = matches.find(([c]) => c.contains(log.fresh));
    if (oldHolder && freshHolder?.[1] !== oldHolder) {
      if (f.contains(log.fresh)) return false;
      // `log.fresh` stands in another part, in the live page or not yet, and takes the kept log.
      log.fresh.replaceWith(log.old);
      log.detached = true;
    }
  }
  for (const { list, fresh: freshList, matches } of plans) {
    // The list's own attributes (the Slots' `--slot-width`) follow its cards, so they are synced, not compared.
    for (const { name } of [...list.attributes]) if (!freshList.hasAttribute(name)) list.removeAttribute(name);
    for (const { name, value } of [...freshList.attributes]) list.setAttribute(name, value);
    const matched = new Set(matches.map(([, current]) => current));
    for (const child of [...list.children]) {
      if (matched.has(child) || leaving(child)) continue;
      if (fading && child.dataset.key !== undefined) fadeOut(child);
      else child.remove();
    }
    const arrived = [];
    // Only a Slot card fades when it changes; a Running card's log peek changes on most refreshes.
    const slots = list.closest('[data-part="slots"]') !== null;
    const targets = matches.map(([fresh, current]) => {
      if (!current) return (arrived.push(fresh), fresh);
      if (plain(current) === plain(fresh)) return current;
      // A graft keeps `current`, and with it the reader's open log: it does not fade.
      const node = swap(current, fresh, log);
      if (slots && node !== current) arrived.push(node);
      return node;
    });
    let at = list.firstElementChild;
    for (const node of targets) {
      // A leaving card keeps its place: stepping over it leaves it where it stands.
      while (at && leaving(at)) at = at.nextElementSibling;
      if (node === at) at = at.nextElementSibling;
      else list.insertBefore(node, at);
    }
    if (fading) for (const node of arrived) if (node.dataset.key !== undefined) fadeIn(node);
  }
  return true;
}

// Swap part `f` in for `o` when reconcile could not diff it, as when the last Running card goes
// ("Nothing is running." has no list) or History gets its first row. The keyed children that come
// or go still fade: the old ones fade out first, and the swap waits for them. Only new keys fade in
// (a changed card that stays does not, unlike a changed Slot card in reconcile). A part holding the
// kept log swaps at once, as the log's move must stay synchronous.
function swapPart(o, f, log, id) {
  if (!fading) return swap(o, f, log);
  const keyed = (root) =>
    keyedLists(root).flatMap((l) => [...l.children].filter((c) => c.dataset.key !== undefined && !leaving(c)));
  const [was, will] = [keyed(o), keyed(f)];
  const [wasKeys, willKeys] = [new Set(was.map((c) => c.dataset.key)), new Set(will.map((c) => c.dataset.key))];
  const gone = was.filter((c) => !willKeys.has(c.dataset.key));
  const arrived = will.filter((c) => !wasKeys.has(c.dataset.key));
  const land = () => {
    if (id !== applied || !o.isConnected) return; // a newer refresh that swapped deals with the part itself
    carryOpen(o, f); // a `<details>` the reader opened during the fade
    if (o.contains(document.activeElement)) hold();
    swap(o, f, log);
    for (const node of arrived) if (node.isConnected) fadeIn(node);
    refocus();
  };
  if (gone.length === 0 || (log && o.contains(log.old))) return land();
  let waiting = gone.length;
  for (const node of gone) fadeOut(node, () => --waiting === 0 && land());
}

// The click whose refresh has not reached its swap. A tick that aborts that refresh takes the
// click over, or its focus targets would never be tried.
let pending;
// Whether the last handled click was a keyboard activation (detail 0).
let keyboard = false;

// `clicked` is the link a click activated: focus follows it, not the page body, across the swap.
async function refresh(link) {
  const clicked = link || pending;
  pending = clicked;
  const id = ++latest;
  const asked = location.search;
  // Raw segments, not URLSearchParams: the server never percent-decodes,
  // so re-encoding breaks `open` and `project`.
  const kept = location.search.slice(1).split('&').filter((s) => s && s.split('=')[0] !== 'tz');
  kept.push('tz=' + -new Date().getTimezoneOffset());
  if (inflight) inflight.abort(); // a slow fetch must not pile up behind the next
  inflight = new AbortController();
  let text;
  try {
    const response = await fetch(location.pathname + '?' + kept.join('&'), { signal: inflight.signal });
    if (!response.ok) return;
    text = await response.text();
  } catch (error) {
    return; // Network trouble or an abort: the next tick retries.
  }
  const next = new DOMParser().parseFromString(text, 'text/html');
  if (id !== latest) return; // a newer refresh has started
  // Read before the close draw sets openFor: focus returns to the card of the Child it was.
  const [was, to] = [openFor, asked].map(openSegment);
  const closing = clicked && !next.querySelector(SECTION) && document.querySelector(SECTION);
  if (closing) {
    openFor = asked; // set before the await: a reopen during the draw must see this Child as closed
    await shadeClose(closing);
    if (id !== latest) return;
  }
  pending = undefined;
  applied = id;
  const shown = LOG + ', ' + READABLE;
  const old = document.querySelector(shown);
  const fresh = next.querySelector(shown);
  // Focus the user moved elsewhere while the click loaded is not taken back.
  const here = document.activeElement;
  const click = here === clicked || here === document.body || here === null ? clicked : undefined;
  const active = click || here;
  const href = active ? active.getAttribute('href') : null;
  // Which of the links sharing this href had focus (Running and History can both link one `?open=`).
  const nth = href === null ? -1 : settled(href).indexOf(active);
  const partOf = (a) => a.closest('[data-part]')?.dataset.part;
  const part = active ? partOf(active) : undefined;
  const nthInPart = !click || href === null ? -1 : settled(href).filter((a) => partOf(a) === part).indexOf(active);
  refocusTo = null;
  if (!click) hold();
  // A keyboard-focused bar is found again by its bucket start, as the window moves on between
  // refreshes. One a mouse click focused shows no figures, so it is not refocused.
  const bar = active && active.closest && active.matches(':focus-visible') ? active.closest(BARS) : null;
  const barStart = bar ? bar.dataset.start : null;
  // A bar dismissed while only hovered is not focused, so every dismissed bar is carried over.
  const hidden = new Set(
    [...document.querySelectorAll(BARS)].filter((li) => li.hasAttribute('data-dismissed')).map((li) => li.dataset.start),
  );
  const keep = !clicked && asked === openFor && old && fresh && old.localName === fresh.localName &&
    old.dataset.log === fresh.dataset.log && old.dataset.readable === fresh.dataset.readable;
  // Tabs and the raw/readable toggle keep the same Child open, so only a changed `open` is a new view to shade.
  const shade = clicked && next.querySelector(SECTION) && to !== was;
  if (!keep) openFor = asked;
  // Render the fresh times as the ones on screen are, and take the log text on screen as
  // current: otherwise Running would differ on every refresh and be swapped each time.
  const now = Math.floor(Date.now() / 1000); // one reading, so both sides age alike
  stamp(document, now);
  stamp(next, now);
  if (keep) {
    if (old.localName === 'ol') fresh.innerHTML = old.innerHTML;
    else fresh.textContent = old.textContent;
  }
  const [top, left] = keep ? [old.scrollTop, old.scrollLeft] : [];
  const log = keep ? { old, fresh, detached: false } : null;
  const whole = skeleton(document) !== skeleton(next);
  const pairs = whole
    ? [[document.body, next.body]]
    : PARTS.flatMap((part) => {
        const fresher = next.querySelectorAll(part);
        return [...document.querySelectorAll(part)].map((o, i) => [o, fresher[i]]);
      });
  const [x, y] = [window.scrollX, window.scrollY];
  const disclosure = active?.closest?.('summary')?.parentElement;
  const disclosed = disclosure && keyed(document).find(([d]) => d === disclosure)?.[1];
  const typed = lengthsTyped();
  settle();
  swapping = true;
  try {
    for (const [o, f] of pairs) {
      carryOpen(o, f);
      if (!whole && plain(o) === plain(f)) continue;
      if (whole) swap(o, f, log);
      else if (!reconcile(o, f, log)) swapPart(o, f, log, id);
    }
  } finally {
    swapping = false;
  }
  fading = true;
  carryLengths(typed);
  const section = shade && document.querySelector(SECTION);
  const drawn = section ? shadeOpen(section) : undefined;
  // Replacing the body's children can move the page; part swaps leave it alone.
  if (whole && (window.scrollX !== x || window.scrollY !== y)) window.scrollTo(x, y);
  // Restore the scroll only once the log is back on the page: setting it forces layout,
  // which a detached element would skip.
  if (log?.detached && old.isConnected) [old.scrollTop, old.scrollLeft] = [top, left];
  // The swap drops keyboard focus. A Slot click always hands it to the log view and scrolls the
  // Child's Running card to the top, since the Slot card sits far above the Running card it opens,
  // even when that Child was already open. Otherwise focus goes back to the same link (after a
  // click, the one in the same part: Slots and the nav's own `/` share an href with the Running
  // card and Close), and only if it is gone to the log view just opened or the card of the Child
  // just closed.
  const slotted = click && to && part === 'slots'
    ? document.querySelector(shown) || document.querySelector('[data-part="open-child"] a[href]')
    : null;
  if (href !== null && (!active.isConnected || active.closest('[data-fade="out"]')) && !slotted) {
    // A Child with no log file has no log view, only its tabs and Close.
    const opened = click && to && to !== was
      ? document.querySelector(shown) || document.querySelector('[data-part="open-child"] a[href]')
      : null;
    const card = click && was && !to
      ? [...document.querySelectorAll('[data-part="running"] a[href], [data-part="history"] a[href]')]
          .find((a) => openSegment(new URL(a.href).search) === was && !a.closest('[data-fade="out"]'))
      : null;
    const links = settled(href);
    const same = click && links.filter((a) => partOf(a) === part)[nthInPart];
    const target = same || opened || card || links[nth] || links[0];
    // A mouse click shut the Look menu, and focus() on an entry in a shut menu does nothing.
    const reachable = target && (target.closest('details:not([open])')?.querySelector('summary') || target);
    // Left to the browser, a script focus keeps the ring of the link that had it, so a mouse click
    // on a link last reached by keyboard would show one on the new target.
    if (reachable) reachable.focus({ preventScroll: true, focusVisible: click ? keyboard : undefined });
  }
  if (slotted) {
    slotted.focus({ preventScroll: true, focusVisible: keyboard });
    // focus() is told not to scroll, so this is the only motion and honours reduced motion. It
    // waits for the log view to finish drawing: a smooth scroll is clamped to the page as it is
    // when it starts. The Child may have finished by now, its log view then in History.
    const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;
    const card = slotted.closest('[data-part="running"] > ul > li') || slotted;
    Promise.resolve(drawn).then(() => {
      if (card.isConnected) card.scrollIntoView({ block: 'start', behavior: reduced ? 'instant' : 'smooth' });
    });
  }
  if (disclosed && !disclosure.isConnected) {
    keyed(document).find(([, key]) => key === disclosed)?.[0].querySelector('summary').focus({ preventScroll: true });
  }
  // A link not found yet, under a part still to swap or behind a card still leaving, is found
  // once that lands.
  refocus();
  const swapped = [...document.querySelectorAll(BARS)];
  // Before focusing below, so the focus does not flash the figures.
  for (const li of swapped) if (hidden.has(li.dataset.start)) li.setAttribute('data-dismissed', '');
  const sameBar = barStart === null || active.isConnected ? null : swapped.find((li) => li.dataset.start === barStart);
  if (sameBar) sameBar.focus({ preventScroll: true, focusVisible: true });
  const theme = next.documentElement.getAttribute('data-theme');
  if (theme) document.documentElement.setAttribute('data-theme', theme);
  else document.documentElement.removeAttribute('data-theme');
  const look = next.documentElement.getAttribute('data-look');
  if (look) document.documentElement.setAttribute('data-look', look);
  else document.documentElement.removeAttribute('data-look');
  const scheme = next.querySelector('meta[name="color-scheme"]');
  if (scheme) document.querySelector('meta[name="color-scheme"]').content = scheme.content;
  watchOlder();
}

// Escape hides the figures of the bar under the pointer or focus, without hiding them from a
// screen reader (WCAG 1.4.13). They come back once the bar is left, so the next visit shows them.
// Only keyboard focus (:focus-visible) shows figures, so a mouse-focused bar is not dismissed.
document.addEventListener('keydown', (event) => {
  if (event.key !== 'Escape') return;
  for (const li of document.querySelectorAll(BARS)) {
    if (li.matches(':hover, :focus-visible')) li.setAttribute('data-dismissed', '');
  }
});
const undismiss = (event) => {
  const li = event.target.closest && event.target.closest(BARS);
  if (!li || li.contains(event.relatedTarget)) return;
  // Browsers differ on whether :hover has updated by the time mouseout fires, so do not read it
  // there; on focusout the pointer has not moved, so it is reliable.
  const stays = event.type === 'mouseout' ? li.matches(':focus-visible') : li.matches(':hover');
  if (!stays) li.removeAttribute('data-dismissed');
};
document.addEventListener('focusout', undismiss);
document.addEventListener('mouseout', undismiss);

const HISTORY = '[data-part="history"]';
const HISTORY_KEYS = HISTORY + ' [data-key]';
const OLDER = HISTORY + ' [data-older]';
const historyKeys = () => [...document.querySelectorAll(HISTORY_KEYS)].map((el) => el.dataset.key);
const capped = () => !!document.querySelector(HISTORY + ' [data-capped]');
let loadingOlder = false;
const TICK_MS = 5000; // the refresh period, and the wait before retrying a failed load
let retryOlder = null; // the pending re-observe after a failed load
let emptyFor = null; // the Older address whose load added nothing, so scrolling does not ask again

// A polite live region for what a load did. The script makes it, so a page without the script has
// none, and it sits outside the parts a refresh swaps; a whole-body swap would take it, so it is
// put back before each use.
const announcer = document.createElement('p');
announcer.className = 'visually-hidden';
announcer.setAttribute('aria-live', 'polite');
announcer.setAttribute('data-announce', '');
document.body.append(announcer);
function announce(text) {
  if (!announcer.isConnected) document.body.append(announcer);
  announcer.textContent = text;
}

// Load the rows the Older link leads to into History without leaving the page: ask the plain
// older page which Child it ends on, put `through=` that Child in the address, and let the
// keyed refresh insert the rows between. Resolves with the number of rows added, 0 when there
// is nothing older or a load is already running. Activation moves focus to the first added row;
// scrolling (`focus: false`) must not.
async function loadOlder(link, { focus = true } = {}) {
  if (loadingOlder) return 0;
  loadingOlder = true;
  const href = link.href;
  let failed = true;
  try {
    let page;
    try {
      const response = await fetch(href);
      if (!response.ok) return 0;
      page = new DOMParser().parseFromString(await response.text(), 'text/html');
    } catch (error) {
      return 0;
    }
    const last = [...page.querySelectorAll(HISTORY_KEYS)].pop();
    if (!last) {
      failed = false;
      emptyFor = href;
      announce('No older Child.');
      return 0;
    }
    const segments = location.search.slice(1).split('&').filter((s) => s && s.split('=')[0] !== 'through');
    segments.push('through=' + last.dataset.key);
    // As in-page links do, so Back leaves the Ledger rather than stepping through loads.
    history.replaceState(null, '', location.pathname + '?' + segments.join('&'));
    // Only the rows grew: the open log, if any, is still the view on screen.
    openFor = location.search;
    const shown = new Set(historyKeys());
    // A timed refresh started meanwhile cancels this one but brings the same rows, and may still be
    // in flight; refreshing again until the rows are in settles it either way.
    // At the cap the server renders the same rows however far `through` reaches, so the key never
    // appears; further refreshes would only re-render a thousand rows.
    for (let tries = 0; tries < 3 && !capped() && !historyKeys().includes(last.dataset.key); tries++) await refresh(false);
    const added = [...document.querySelectorAll(HISTORY_KEYS)].filter((el) => !shown.has(el.dataset.key));
    const cap = document.querySelector(HISTORY + ' [data-capped]');
    // No rows and no cap means every refresh failed, not that nothing is older: stay quiet and let
    // the next tick insert them, rather than telling the reader History has ended.
    if (!added.length && !cap) return 0;
    failed = false;
    // The Older link's address changed with the load, so the refresh cannot refocus it.
    const first = added[0];
    if (focus && first) {
      const target = first.querySelector('a[href]') || first;
      if (target === first) first.tabIndex = -1;
      target.focus();
    }
    const loaded = added.length === 1 ? 'Loaded 1 older Child.' : `Loaded ${added.length} older Children.`;
    const end = cap ? cap.textContent.trim() : document.querySelector(HISTORY + ' [data-older]') === null ? 'No older Child.' : '';
    announce([added.length ? loaded : '', end].filter(Boolean).join(' '));
    return added.length;
  } finally {
    loadingOlder = false;
    // Observing again at once would report the link still in view and retry back-to-back while the
    // server is down; wait a tick instead.
    clearTimeout(retryOlder);
    if (failed) retryOlder = setTimeout(() => watchOlder(true), TICK_MS);
    else watchOlder(true);
  }
}

// Start loading when the Older link nears the view. Refreshing replaces the link, so each one is
// observed afresh; without IntersectionObserver the link just works when activated.
let watched = null;
const nearing = typeof IntersectionObserver === 'function'
  ? new IntersectionObserver((entries) => {
      const link = document.querySelector(OLDER);
      if (!entries.some((e) => e.isIntersecting) || !link || loadingOlder || capped() || link.href === emptyFor) return;
      loadOlder(link, { focus: false });
    }, { rootMargin: '0px 0px 400px 0px' })
  : null;
function watchOlder(again = false) {
  if (!nearing) return;
  const link = document.querySelector(OLDER);
  if (link === watched && !again) return;
  // Observing afresh reports the link's state again, which a load that ended while it was in view needs.
  if (watched) nearing.unobserve(watched);
  watched = link;
  if (link) nearing.observe(link);
}

document.addEventListener('click', (event) => {
  // One script path opens and shuts the abort dialog in every browser: HTML's command attributes
  // are missing from Safari before 26.2, so no button names the dialog to the browser itself.
  const control = event.target.closest && event.target.closest('button[data-abort], button[data-close]');
  if (control) {
    // A click on the drawing inside a disabled glyph still reaches here.
    if (control.disabled) return;
    if (control.hasAttribute('data-close')) control.closest('dialog')?.close();
    else document.getElementById(control.dataset.abort)?.showModal();
    return;
  }
  const link = event.target.closest && event.target.closest('a[href]');
  if (!link || event.defaultPrevented || event.button !== 0) return;
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  if (link.hasAttribute('data-older')) {
    // Past the depth cap the Older link is a page load, so the browser keeps the page it came from for Back.
    if (!link.closest('[data-part="history"]')?.querySelector('[data-capped]')) {
      event.preventDefault();
      loadOlder(link);
    }
    return;
  }
  // The list pages' own links are ordinary page loads.
  if (location.pathname === '/projects' || location.pathname === '/events') return;
  const to = new URL(link.getAttribute('href'), location.href);
  if (to.origin !== location.origin || to.pathname !== '/') return;
  event.preventDefault();
  // Choosing the look already shown leaves the body as it was, so nothing would shut the menu.
  // A keyboard activation (detail 0) keeps it open: focus on an entry in a shut menu is lost, and
  // carryOpen reopens the menu on the fresh page for refresh() to refocus the chosen entry.
  if (event.detail !== 0) link.closest('details[open]')?.removeAttribute('open');
  keyboard = event.detail === 0;
  history.replaceState(null, '', to);
  refresh(link).then(follow);
});

// The button that opened a dialog may have been replaced by a refresh while it was open, leaving
// the browser no element to hand focus back to: it goes to the button now standing there.
document.addEventListener(
  'close',
  (event) => {
    const dialog = event.target;
    const active = document.activeElement;
    if (active && active !== document.body && active.isConnected && !dialog.contains(active)) return;
    const opener = [...document.querySelectorAll('button[data-abort]')].find(
      (b) => b.dataset.abort === dialog.id,
    );
    opener?.focus({ preventScroll: true });
  },
  true,
);

const visible = () => document.visibilityState === 'visible';
// Read at each firing, not once: a link swap changes the address without a reload. As on the
// server, the first `live=` segment decides and only `off` pauses: `?live=on&live=off` is live.
const live = () =>
  visible() && location.search.slice(1).split('&').find((s) => s.startsWith('live=')) !== 'live=off';
// Follow the open log: ask `/log` only for the bytes past what is on screen.
let followed = null; // a `pre`, or the readable `ol`
let offset = null; // byte length already shown, or null to start again from the end
let decoder = null;
let following = false;

async function follow() {
  const at = document.querySelector(LOG + ', ' + READABLE);
  if (at !== followed) [followed, offset] = [at, null]; // closed, or another tab or Child
  if (!followed || !live() || following) return;
  following = true;
  const el = followed;
  const readable = el.localName === 'ol';
  try {
    const range = offset === null ? 'bytes=-65536' : 'bytes=' + offset + '-';
    const headers = readable ? { Range: range, 'Log-View': 'readable' } : { Range: range };
    const response = await fetch(readable ? el.dataset.readable : el.dataset.log, {
      headers,
      signal: AbortSignal.timeout(10000),
    });
    const contentRange = response.headers.get('Content-Range') || '';
    if (el !== followed) return; // the view changed while this was in flight
    if (response.status === 416) {
      // A start equal to the length is no news; one beyond it is a replaced log.
      if (offset !== null && offset > Number(contentRange.split('/')[1])) offset = null;
      return;
    }
    if (!response.ok) return;
    if (readable) {
      if (response.status !== 206) return;
      const html = await response.text();
      if (el !== followed) return;
      // The server escapes the rows, so its markup is parsed inertly and moved in.
      const rows = document.createElement('template');
      rows.innerHTML = html;
      const bottom = el.scrollTop + el.clientHeight >= el.scrollHeight - 2;
      const restart = offset === null;
      if (restart) el.replaceChildren(rows.content);
      else el.append(rows.content);
      if (restart || bottom) el.scrollTop = el.scrollHeight;
      // The range ends at the last whole line's newline, so the next one starts just past it.
      const end = /^bytes \d+-(\d+)\//.exec(contentRange);
      offset = end ? Number(end[1]) + 1 : null;
      return;
    }
    const bytes = await response.arrayBuffer();
    if (el !== followed) return;
    const start = response.status === 206 ? Number(/^bytes (\d+)-/.exec(contentRange)[1]) : 0;
    const restart = offset === null || response.status === 200;
    // Byte offsets, not characters: a cut can split a UTF-8 sequence, so decode as a stream.
    if (restart) decoder = new TextDecoder();
    let text = decoder.decode(bytes, { stream: true });
    // A suffix cut lands mid-line; drop to the next line, as the server's own render does.
    if (restart && start > 0) text = text.slice(text.indexOf('\n') + 1);
    const bottom = el.scrollTop + el.clientHeight >= el.scrollHeight - 2;
    if (restart) el.textContent = text;
    else el.append(text);
    if (restart || bottom) el.scrollTop = el.scrollHeight;
    offset = start + bytes.byteLength;
  } catch (error) {
    // Network trouble or a timeout: the next tick retries.
  } finally {
    following = false;
  }
}

// Mirror compact_duration and ago in pages.rs; keep the formats identical.
function compact(s) {
  if (s < 60) return s + 's';
  const m = Math.floor(s / 60);
  if (m < 60) return m < 10 && s % 60 > 0 ? m + 'm ' + (s % 60) + 's' : m + 'm';
  const h = Math.floor(m / 60);
  if (h < 48) return h + 'h ' + (m % 60) + 'm';
  return Math.floor(h / 24) + 'd ' + (h % 24) + 'h';
}

function ago(s) {
  if (s < 10) return 'just now';
  const [count, unit] =
    s < 60 ? [s, 'second']
    : s < 3600 ? [Math.floor(s / 60), 'minute']
    : s < 86400 ? [Math.floor(s / 3600), 'hour']
    : [Math.floor(s / 86400), 'day'];
  return count + ' ' + unit + (count === 1 ? '' : 's') + ' ago';
}

// Rewrite the times under `root` from their epoch seconds. Only a changed text is set:
// replacing the text node would drop a selection inside it.
function stamp(root, now = Math.floor(Date.now() / 1000)) {
  const set = (el, text) => {
    if (el.textContent !== text) el.textContent = text;
  };
  // The server clamps a future stamp to zero; so must a browser whose clock runs behind.
  for (const el of root.querySelectorAll('[data-since]')) set(el, compact(Math.max(0, now - Number(el.dataset.since))));
  for (const el of root.querySelectorAll('[data-ago]')) set(el, 'Status written ' + ago(Math.max(0, now - Number(el.dataset.ago))));
}

const tick = () => live() && refresh();
setInterval(tick, TICK_MS);
setInterval(follow, 2000);
setInterval(() => live() && stamp(document), 1000);
document.addEventListener('visibilitychange', tick);
document.addEventListener('visibilitychange', follow);
tick();
follow();
watchOlder();

// A settings block's Copy button puts its flake text on the clipboard. Delegated, because a
// refresh replaces the cards. `clipboard` is absent outside a secure origin; the text stays selectable.
document.addEventListener('click', (event) => {
  const button = event.target.closest?.('button.copy');
  const text = button?.parentElement.querySelector('pre')?.textContent;
  if (text === undefined || !navigator.clipboard) return;
  navigator.clipboard.writeText(text).then(() => {
    button.textContent = 'Copied';
    setTimeout(() => (button.textContent = 'Copy'), 1500);
  }, () => {});
});
