import type { PrChecks, PrLinkView, PrStatus } from './types';

export type ChipPullRequest = PrLinkView;
export type PullRequestState =
  'draft' | 'open' | 'pending' | 'failed' | 'ready' | 'merged' | 'closed';

const STATE_OF: Record<PrStatus, PullRequestState> = {
  merged: 'merged',
  closed: 'closed',
  draft: 'draft',
  checks_failed: 'failed',
  checks_pending: 'pending',
  ready: 'ready',
  open: 'open',
};

/** The state shown for a pull request: the server's `status` (D6), named as the chip names it. */
export function pullRequestState(pr: Pick<PrLinkView, 'status'>): PullRequestState {
  return STATE_OF[pr.status];
}

const plural = (n: number, word: string): string => `${String(n)} ${word}${n === 1 ? '' : 's'}`;

/** How a checks line is marked: a cross, a clock or a tick. */
export type ChecksMark = 'failed' | 'pending' | 'passed';

const failedLine = (failed: number, total: number) => ({
  text: `${String(failed)} of ${plural(total, 'check')} failed`,
  mark: 'failed' as const,
});
const runningLine = (pending: number, total: number) => ({
  text: `${String(pending)} of ${plural(total, 'check')} running`,
  mark: 'pending' as const,
});

/**
 * The popover's checks line (mockup `.thp-ro`), or null when there is nothing to say: an open or
 * closed pull request, a pending status with no check running yet, a draft without checks and a
 * merged pull request whose base GitHub has not named. A draft's line follows its counts, and a
 * merged pull request names the branch it went into (mockup #429 and #412).
 */
export function checksLine(
  pr: Pick<PrLinkView, 'status' | 'checks' | 'base_ref'>,
): { text: string; mark: ChecksMark } | null {
  const { total, failed, pending }: PrChecks = pr.checks;
  switch (pr.status) {
    case 'checks_failed':
      return failedLine(failed, total);
    case 'ready':
      return {
        text: total === 1 ? '1 check passed' : `All ${String(total)} checks passed`,
        mark: 'passed',
      };
    case 'checks_pending':
      return pending > 0 ? runningLine(pending, total) : null;
    case 'draft':
      if (total === 0) return null;
      if (failed > 0) return failedLine(failed, total);
      if (pending > 0) return runningLine(pending, total);
      return { text: 'Checks pass', mark: 'passed' };
    case 'merged':
      return pr.base_ref ? { text: `Merged into ${pr.base_ref}`, mark: 'passed' } : null;
    default:
      return null;
  }
}

const RANK: Record<PrLinkView['state'], number> = { open: 0, merged: 1, closed: 2 };

/**
 * Most relevant first: open (draft and the check states included) before merged before closed;
 * within a rank the newest first. The API lists links oldest first, so newest means later in the
 * array.
 */
export function orderPullRequests<T extends Pick<PrLinkView, 'state'>>(
  pullRequests: readonly T[],
): T[] {
  return pullRequests
    .map((pr, index) => ({ pr, index }))
    .sort((a, b) => RANK[a.pr.state] - RANK[b.pr.state] || b.index - a.index)
    .map(({ pr }) => pr);
}
