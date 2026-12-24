// The server renders everything; this only re-fetches the page and swaps it in.
const OPEN = 'section[aria-label="Open Child"]';
const LOGS = 'ul[aria-label="Logs"]';
let latest = 0;
let openFor = location.search; // the query the Open Child section on screen was rendered for

async function refresh(clicked) {
  const id = ++latest;
  const asked = location.search;
  // Raw segments, not URLSearchParams: the server never percent-decodes,
  // so re-encoding breaks `open` and `project`.
  const kept = location.search.slice(1).split('&').filter((s) => s && s.split('=')[0] !== 'tz');
  kept.push('tz=' + -new Date().getTimezoneOffset());
  try {
    const response = await fetch(location.pathname + '?' + kept.join('&'));
    if (!response.ok) return;
    const next = new DOMParser().parseFromString(await response.text(), 'text/html');
    if (id !== latest) return; // a newer refresh has started
    const old = document.querySelector(OPEN);
    const fresh = next.querySelector(OPEN);
    // Look all four up before mutating: a missing one must not leave a half-done swap.
    const parts = [old, fresh].flatMap((s) => (s ? [s.querySelector('h2'), s.querySelector(LOGS)] : []));
    const active = document.activeElement;
    const href = clicked || !active ? null : active.getAttribute('href');
    // Keep the open log's body and its scroll unless a click chose a different view.
    if (parts.length === 4 && parts.every(Boolean) && !clicked && asked === openFor) {
      parts[0].replaceWith(parts[2]);
      parts[1].replaceWith(parts[3]);
      // Never detach `old`: taking a scrolled element out of the document resets its scroll.
      const kids = [...next.body.childNodes];
      const at = kids.indexOf(fresh);
      for (const node of [...document.body.childNodes]) if (node !== old) node.remove();
      old.before(...kids.slice(0, at));
      old.after(...kids.slice(at + 1));
    } else {
      openFor = asked;
      document.body.replaceChildren(...next.body.childNodes);
    }
    // The swap drops keyboard focus; put it back on the same link.
    if (href !== null && !active.isConnected) {
      const same = [...document.querySelectorAll('a[href]')].find((a) => a.getAttribute('href') === href);
      if (same) same.focus();
    }
    const theme = next.documentElement.getAttribute('data-theme');
    if (theme) document.documentElement.setAttribute('data-theme', theme);
    else document.documentElement.removeAttribute('data-theme');
    const scheme = next.querySelector('meta[name="color-scheme"]');
    if (scheme) document.querySelector('meta[name="color-scheme"]').content = scheme.content;
  } catch (error) {
    // Network trouble: the next tick retries.
  }
}

document.addEventListener('click', (event) => {
  const link = event.target.closest && event.target.closest('a[href]');
  if (!link || event.defaultPrevented || event.button !== 0) return;
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const to = new URL(link.href, location.href);
  if (to.origin !== location.origin || to.pathname !== '/') return;
  event.preventDefault();
  history.replaceState(null, '', to);
  refresh(true);
});

const visible = () => document.visibilityState === 'visible';
// A swap would clear a selection the user may be about to copy.
const tick = () => visible() && !String(document.getSelection()) && refresh(false);
setInterval(tick, 5000);
document.addEventListener('visibilitychange', tick);
if (visible()) refresh(false);
