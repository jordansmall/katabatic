// Where a Project's Tracker has pages to link to, shared by the Ledger's cards, the History's rows
// and the Child page. A neutral module: history.ts imports child.ts, so child.ts cannot import history.ts.

import { isPlain } from './sentences.ts';

type Tracker = { name: string; scope: string };

/** `https://github.com/<owner>/<repo>` for a GitHub Tracker whose scope is plain; no other Tracker has pages to link to. */
export function repositoryOf(tracker: Tracker | null | undefined): string | null {
  if (tracker === undefined || tracker === null || tracker.name !== 'github') return null;
  const [owner, repo, ...rest] = tracker.scope.split('/');
  const plain = (segment: string | undefined): segment is string => segment !== undefined && isPlain(segment) && segment !== '.' && segment !== '..';
  return rest.length === 0 && plain(owner) && plain(repo) ? `https://github.com/${owner}/${repo}` : null;
}

/** Where "waiting on CI" links: the CI run when known, else the pull request. Only a GitHub Tracker has pages to link to. */
export function ciHref(repository: string | null, wait: { pr: number | null; run: number | null }): string | null {
  if (repository === null) return null;
  if (wait.run !== null) return `${repository}/actions/runs/${wait.run}`;
  return wait.pr === null ? null : `${repository}/pull/${wait.pr}`;
}
