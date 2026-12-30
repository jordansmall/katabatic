// The part of `fetch` the data layer reads, so a test can stand in for the network.

export type Fetch = (
  url: string,
  init?: { headers: Record<string, string>; method?: string; body?: string },
) => Promise<{ status: number; headers: { get(name: string): string | null }; json(): Promise<unknown> }>;

// `no-store` keeps the browser's own cache out of it: a revalidation there would hide the 304 from the page.
export const realFetch: Fetch = (url, init) => fetch(url, { ...init, cache: 'no-store' });

/** The response header every API answer names the server's build in. */
export const BUILD_HEADER = 'X-Katabatic-Build';
