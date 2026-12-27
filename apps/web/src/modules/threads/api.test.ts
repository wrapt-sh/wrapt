import { describe, expect, it } from 'vitest';
import {
  approvalsQuery,
  contextQuery,
  membersQuery,
  optionsQuery,
  poolBucketsQuery,
  poolSummaryQuery,
  threadListQuery,
  threadQuery,
} from './api';

describe('threads query keys (AG6b D4, ADR-0021)', () => {
  it('keys the entity by its ref', () => {
    expect(threadQuery('TH-4').queryKey).toEqual(['threads', 'entity', 'TH-4']);
  });

  it('puts every list page in collection threads, keyed by its parameters', () => {
    expect(threadListQuery({ group: 'open' }).queryKey).toEqual([
      'threads',
      'list',
      'threads',
      { group: 'open' },
    ]);
    expect(threadListQuery({ group: 'finished', cursor: 'c2', limit: 20 }).queryKey).toEqual([
      'threads',
      'list',
      'threads',
      { group: 'finished', cursor: 'c2', limit: 20 },
    ]);
    expect(threadListQuery({ group: 'open', owner: 'u1', task: 'T-205', q: 'x' }).queryKey).toEqual(
      ['threads', 'list', 'threads', { group: 'open', owner: 'u1', task: 'T-205', q: 'x' }],
    );
  });

  it('keys the auxiliary data under aux', () => {
    expect(optionsQuery().queryKey).toEqual(['threads', 'aux', 'options']);
    expect(poolBucketsQuery().queryKey).toEqual(['threads', 'aux', 'pool.buckets']);
    expect(poolSummaryQuery().queryKey).toEqual(['threads', 'aux', 'pool.summary']);
    expect(approvalsQuery('TH-4').queryKey).toEqual(['threads', 'aux', 'approvals', 'TH-4']);
    expect(membersQuery('TH-4').queryKey).toEqual(['threads', 'aux', 'members', 'TH-4']);
    expect(contextQuery('TH-4').queryKey).toEqual(['threads', 'aux', 'context', 'TH-4']);
  });
});

describe('the live steps (AG6a: threads.thread.updated with changes.steps)', () => {
  it('does not poll: the detail refetches on entity:TH-n', () => {
    const options = threadQuery('TH-4') as unknown as { refetchInterval?: unknown };
    expect(options.refetchInterval).toBeUndefined();
  });
});
