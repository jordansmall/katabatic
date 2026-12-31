/** A clock that stops at the first moment it is asked for with `frozen` true, so figures drawn from it stop moving. */
export function freezable(now: () => number): (frozen: boolean) => number {
  let stopped: number | null = null;
  return (frozen) => {
    if (frozen && stopped === null) stopped = now();
    return stopped ?? now();
  };
}

/** The page's clock, in epoch seconds; `read` gives epoch milliseconds. */
export const pageNow = (read: () => number = Date.now): number => read() / 1000;
