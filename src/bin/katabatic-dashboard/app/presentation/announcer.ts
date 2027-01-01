// A polite live region for what a load did. It sits on `body`, outside `#app`, so no redraw owns or replaces it: a
// region rebuilt along with the text it carries is often not spoken.
const region = document.createElement('p');
region.className = 'visually-hidden';
region.setAttribute('aria-live', 'polite');
document.body.append(region);

let pending: ReturnType<typeof setTimeout> | undefined;

/** Have assistive technology say `text` without taking focus. The same sentence again is said again. */
export function announce(text: string): void {
  // Text identical to what is already there changes nothing a screen reader can see, so it is emptied first and the
  // sentence put back on a later turn, which is the change it hears.
  clearTimeout(pending);
  region.textContent = '';
  pending = setTimeout(() => {
    region.textContent = text;
  }, 50);
}
