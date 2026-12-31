// The page's own query string as links must rebuild it: segments as received, never decoded, so
// a malformed one survives a link as it came. Mirrors `Query` in query.rs.

export type PageQuery = {
  readonly segments: readonly string[];
  /** This query minus every segment named `name`. */
  without(name: string): PageQuery;
  /** The query of a link with `name` set to `value`, or dropped for `null`; `?` leads unless nothing remains. */
  with(name: string, value: string | null): string;
  /** The query of a link that keeps only the `look`, `theme` and `live` settings. */
  settings(): string;
  /** The first value of `name`; `null` for a segment without `=`. */
  get(name: string): string | null;
};

// `tz` is not a setting of this page: it reads the browser's own time zone.
const SETTINGS = ['look', 'theme', 'live'];

const queryOf = (segments: readonly string[]): PageQuery => ({
  segments,
  without: (name) => queryOf(segments.filter((segment) => segment.split('=')[0] !== name)),
  with(name, value) {
    const joined = [...this.without(name).segments, ...(value === null ? [] : [`${name}=${value}`])];
    return joined.length === 0 ? '' : `?${joined.join('&')}`;
  },
  settings() {
    const kept = segments.filter((segment) => SETTINGS.includes(segment.split('=')[0] ?? '') && segment.includes('='));
    return kept.length === 0 ? '' : `?${kept.join('&')}`;
  },
  get(name) {
    const segment = segments.find((segment) => segment.startsWith(`${name}=`));
    return segment === undefined || name === '' ? null : segment.slice(name.length + 1);
  },
});

const segmentsOf = (search: string): string[] => search.replace(/^\?/, '').split('&').filter((segment) => segment !== '');

/** `search` is `location.search`, with or without its leading `?`. */
export const parseQuery = (search: string): PageQuery =>
  queryOf(segmentsOf(search).filter((segment) => segment.split('=')[0] !== 'tz'));

/** Like `parseQuery`, but keeps `tz`: for rewriting the address bar, which must not lose what it did not own. */
export const rawQuery = (search: string): PageQuery => queryOf(segmentsOf(search));

/** The address of the Ledger with no Child open: `open` and the `tab` that belonged to it are dropped. */
export const ledgerWithoutChild = (query: PageQuery): string => `/${query.without('open').with('tab', null)}`;

const OPEN_CHILD = ['open', 'tab', 'log'];

/** Whether `from` and `to` differ at most in `open`, `tab` and `log`: the rest of the query must match segment for segment, in order. */
export const differsOnlyInOpenChild = (from: PageQuery, to: PageQuery): boolean => {
  const rest = (query: PageQuery): string => query.segments.filter((segment) => !OPEN_CHILD.includes(segment.split('=')[0] ?? '')).join('&');
  return rest(from) === rest(to);
};
