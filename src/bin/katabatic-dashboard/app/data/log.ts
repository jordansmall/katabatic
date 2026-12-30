// Following an open log: what to ask `/log` for next, and what each answer adds to what is shown.
// The log is read by byte ranges, so only what is new crosses the wire; the server's own answers
// (logs.rs `read`) are what the cases below follow.

/** The part of a `fetch` response the follower reads, so a test can stand in for the network. */
export type LogResponse = {
  status: number;
  headers: { get(name: string): string | null };
  arrayBuffer(): Promise<ArrayBuffer>;
  text(): Promise<string>;
};
export type LogFetch = (url: string, headers: Record<string, string>) => Promise<LogResponse>;

/** A log as written, or as rows (its escaped markup); the same address serves either. */
export type LogView = 'raw' | 'readable';

/** `replace`: what is shown goes, and `content` is all of it. `append`: `content` goes after what is shown. `unreadable`: the log is there but its text is not. */
export type LogChange = { kind: 'replace' | 'append'; content: string } | { kind: 'unreadable' };

const TAIL = 65536;

/**
 * Follows one log, as one view of it. A new follower is made when the log on show changes, and the old one
 * stopped: what it was still waiting for is then of a view that is gone.
 */
export function createLogFollower(address: string, view: LogView, get: LogFetch) {
  let decoder = new TextDecoder();
  // Bytes of the log already shown, or `null` to start again from its end.
  let offset: number | null = null;
  let stopped = false;
  let asking = false;
  let unreadable = false;

  async function ask(): Promise<LogChange | null> {
    const range = offset === null ? `bytes=-${TAIL}` : `bytes=${offset}-`;
    const response = await get(address, view === 'readable' ? { Range: range, 'Log-View': 'readable' } : { Range: range });
    const contentRange = response.headers.get('Content-Range') ?? '';
    if (stopped) return null;
    if (response.status === 404) {
      // The log is named but its text is not there to read. Said once; if it comes back it is shown whole.
      const said = unreadable;
      [unreadable, offset] = [true, null];
      return said ? null : { kind: 'unreadable' };
    }
    if (response.status === 416) {
      // A start equal to the length is no news; one beyond it is a log that was replaced.
      if (offset !== null && offset > Number(contentRange.split('/')[1])) offset = null;
      return null;
    }
    if (response.status !== 200 && response.status !== 206) return null;
    const whole = offset === null || response.status === 200 || unreadable;
    if (view === 'readable') {
      if (response.status !== 206) return null;
      const html = await response.text();
      if (stopped) return null;
      // The range ends at the last whole line's newline, so the next one starts just past it.
      const end = /^bytes \d+-(\d+)\//.exec(contentRange);
      offset = end ? Number(end[1]) + 1 : null;
      unreadable = false;
      return { kind: whole ? 'replace' : 'append', content: html };
    }
    const bytes = await response.arrayBuffer();
    if (stopped) return null;
    const start = response.status === 206 ? Number(/^bytes (\d+)-/.exec(contentRange)?.[1] ?? 0) : 0;
    // Byte offsets, not characters: a cut can split a UTF-8 sequence, so decode as a stream.
    if (whole) decoder = new TextDecoder();
    let text = decoder.decode(bytes, { stream: true });
    // A cut from the end lands mid-line; drop to the next line, as the server's own render does.
    if (whole && start > 0) text = text.slice(text.indexOf('\n') + 1);
    offset = start + bytes.byteLength;
    unreadable = false;
    return { kind: whole ? 'replace' : 'append', content: text };
  }

  return {
    /** Asks once, unless an ask is still out; the change to make to what is shown, or `null` for none. */
    async step(): Promise<LogChange | null> {
      if (stopped || asking) return null;
      asking = true;
      try {
        return await ask();
      } catch {
        // Network trouble or a timeout: what is shown stays, and the next step asks again from the same place.
        return null;
      } finally {
        asking = false;
      }
    },
    stop(): void {
      stopped = true;
    },
  };
}

/** How often a followed log is asked for more. */
export const FOLLOW_MS = 2000;

/**
 * Whether the open log is followed now: while the page is visible, and not paused by `live=off` in `search`.
 * As on the server, the first `live=` segment decides: `?live=on&live=off` is live.
 */
export const following = (search: string, visible: boolean): boolean =>
  visible && search.replace(/^\?/, '').split('&').find((segment) => segment.startsWith('live=')) !== 'live=off';

/** A log read from the server; a stalled ask gives up after 10 s so the next one can be made. */
export const realLogFetch: LogFetch = (url, headers) =>
  fetch(url, { headers, signal: AbortSignal.timeout(10000), cache: 'no-store' });
