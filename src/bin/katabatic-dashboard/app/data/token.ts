// The token the server puts in a page that has actions on, and in no other.

/** The part of a `Document` this reads, so a test needs no DOM. */
export type TokenSource = { querySelector(selector: string): { getAttribute(name: string): string | null } | null };

/** `null` when the page carries none: the server then refuses every action, so the page offers none. */
export function readToken(source: TokenSource): string | null {
  const content = source.querySelector('meta[name="katabatic-token"]')?.getAttribute('content');
  return content ? content : null;
}
