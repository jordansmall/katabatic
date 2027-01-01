// The marker that asks for the next older page of a list (History or Events) when it comes near the view.

import { useEffect, useRef } from 'preact/hooks';

/** How far below the view the end of a list starts a load. */
const LOAD_MARGIN = '400px';

/**
 * An empty marker after the last row that asks for the next older page when it comes near the view. An observer
 * reports only a change of intersection, so the marker is keyed by the last row: each load mounts a fresh
 * one, which reports at once and so fills a page that is still short. It is neither focusable nor announced.
 */
export function LoadMarker({ onOlder }: { onOlder: () => void }) {
  const element = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = element.current;
    if (el === null) return;
    let observer: IntersectionObserver | null = null;
    // Watching again on return to the tab reports afresh a marker that stayed in range while no load was made.
    const watch = (): void => {
      observer?.disconnect();
      observer = null;
      if (document.visibilityState !== 'visible') return;
      observer = new IntersectionObserver((entries) => entries.some((entry) => entry.isIntersecting) && onOlder(), { rootMargin: LOAD_MARGIN });
      observer.observe(el);
    };
    watch();
    document.addEventListener('visibilitychange', watch);
    return () => {
      document.removeEventListener('visibilitychange', watch);
      observer?.disconnect();
    };
  }, [onOlder]);
  return <div ref={element} aria-hidden="true" data-load-older="" />;
}
