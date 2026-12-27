import { describe, expect, it } from 'vitest';
import { checksLine, orderPullRequests, pullRequestState, type ChipPullRequest } from './pr-chip';

const STATUS_OF: Record<ChipPullRequest['state'], ChipPullRequest['status']> = {
  open: 'open',
  merged: 'merged',
  closed: 'closed',
};

const pr = (number: number, state: ChipPullRequest['state'], draft = false): ChipPullRequest => ({
  id: `pr-${String(number)}`,
  repo: 'acme/app',
  number,
  url: `https://github.example/acme/app/pull/${String(number)}`,
  head_branch: `feature-${String(number)}`,
  state,
  draft,
  status: draft && state === 'open' ? 'draft' : STATUS_OF[state],
  checks: { total: 0, failed: 0, pending: 0 },
});

describe('pullRequestState', () => {
  it.each([
    ['merged', 'merged'],
    ['closed', 'closed'],
    ['draft', 'draft'],
    ['checks_failed', 'failed'],
    ['checks_pending', 'pending'],
    ['ready', 'ready'],
    ['open', 'open'],
  ] as const)('maps the %s status to %s', (status, state) => {
    expect(pullRequestState({ status })).toBe(state);
  });
});

describe('checksLine', () => {
  const line = (status: ChipPullRequest['status'], total: number, failed = 0, pending = 0) =>
    checksLine({ status, checks: { total, failed, pending } });

  it('counts the failed checks', () => {
    expect(line('checks_failed', 9, 2)).toEqual({ text: '2 of 9 checks failed', mark: 'failed' });
    expect(line('checks_failed', 1, 1)).toEqual({ text: '1 of 1 check failed', mark: 'failed' });
  });

  it('says every check passed for a ready pull request', () => {
    expect(line('ready', 9)).toEqual({ text: 'All 9 checks passed', mark: 'passed' });
    expect(line('ready', 1)).toEqual({ text: '1 check passed', mark: 'passed' });
  });

  it('counts the running checks', () => {
    expect(line('checks_pending', 9, 0, 3)).toEqual({
      text: '3 of 9 checks running',
      mark: 'pending',
    });
    expect(line('checks_pending', 1, 0, 1)).toEqual({
      text: '1 of 1 check running',
      mark: 'pending',
    });
  });

  // The mockup draws a draft's checks ("Checks pass").
  it("follows a draft's checks", () => {
    expect(line('draft', 9)).toEqual({ text: 'Checks pass', mark: 'passed' });
    expect(line('draft', 9, 2, 3)).toEqual({ text: '2 of 9 checks failed', mark: 'failed' });
    expect(line('draft', 9, 0, 3)).toEqual({ text: '3 of 9 checks running', mark: 'pending' });
    expect(line('draft', 0)).toBeNull();
  });

  // The mockup draws "Merged into staging".
  it('names the branch a merged pull request went into', () => {
    const checks = { total: 9, failed: 0, pending: 0 };
    expect(checksLine({ status: 'merged', checks, base_ref: 'staging' })).toEqual({
      text: 'Merged into staging',
      mark: 'passed',
    });
    expect(checksLine({ status: 'merged', checks, base_ref: null })).toBeNull();
    expect(checksLine({ status: 'merged', checks })).toBeNull();
  });

  it('has no line without a running check, or for open and closed pull requests', () => {
    expect(line('checks_pending', 0)).toBeNull();
    for (const status of ['open', 'closed'] as const) expect(line(status, 9, 2, 3)).toBeNull();
  });
});

describe('orderPullRequests', () => {
  it('puts open before merged before closed', () => {
    const ordered = orderPullRequests([pr(1, 'closed'), pr(2, 'merged'), pr(3, 'open')]);
    expect(ordered.map((p) => p.number)).toEqual([3, 2, 1]);
  });

  it('ranks a draft with the open ones', () => {
    const ordered = orderPullRequests([pr(1, 'merged'), pr(2, 'open', true), pr(3, 'closed')]);
    expect(ordered.map((p) => p.number)).toEqual([2, 1, 3]);
  });

  it('puts the newest (later in the list) first within a rank', () => {
    const ordered = orderPullRequests([
      pr(1, 'open'),
      pr(2, 'open', true),
      pr(3, 'merged'),
      pr(4, 'merged'),
    ]);
    expect(ordered.map((p) => p.number)).toEqual([2, 1, 4, 3]);
  });

  it('does not change its input', () => {
    const input = [pr(1, 'closed'), pr(2, 'open')];
    orderPullRequests(input);
    expect(input.map((p) => p.number)).toEqual([1, 2]);
  });
});
