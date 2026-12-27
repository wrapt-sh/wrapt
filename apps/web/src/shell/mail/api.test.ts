import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import { createStubApi } from '@/data/api';
import { isMailNotEnabled, isSendUncertain409, sendMutationOptions, sentQuery } from './api';
import { failedText } from './copy';

describe('sentQuery', () => {
  it('has the shell list key with the filter in its params', () => {
    const query = sentQuery(createStubApi(), { sourceKind: 'crm_person', sourceRef: 'P-12' });
    expect(query.queryKey.slice(0, 3)).toEqual(['shell', 'list', 'mail_sent']);
    expect(JSON.stringify(query.queryKey)).toContain('P-12');
  });

  it('continues from next_cursor and stops without one', () => {
    const query = sentQuery(createStubApi(), {
      sourceKind: 'campaign_partner',
      sourceRef: 'partner-1',
    });
    expect(query.initialPageParam).toBeNull();
    expect(query.getNextPageParam({ items: [], next_cursor: 'abc' })).toBe('abc');
    expect(query.getNextPageParam({ items: [], next_cursor: null })).toBeUndefined();
  });
});

describe('sendMutationOptions', () => {
  it('never retries by itself: a send that may have reached Gmail is the person’s to repeat', () => {
    expect(sendMutationOptions(createStubApi()).retry).toBe(false);
  });
});

describe('isMailNotEnabled', () => {
  it('reads the problem `reason` of a 409 (code stays `conflict`)', () => {
    const problem = (reason: string) => ({
      type: 'https://wrapt.example/problems/conflict',
      title: 'Conflict',
      status: 409,
      code: 'conflict',
      reason,
    });
    const conflict = new ApiError({
      kind: 'conflict',
      status: 409,
      code: 'conflict',
      problem: problem('mail_not_enabled'),
    });
    const inFlight = new ApiError({
      kind: 'conflict',
      status: 409,
      code: 'conflict',
      problem: problem('in_flight'),
    });
    const other = new ApiError({ kind: 'conflict', status: 409, code: 'conflict' });
    const reconnect = new ApiError({
      kind: 'conflict',
      status: 409,
      code: 'conflict',
      problem: problem('reconnect_needed'),
    });
    expect(isMailNotEnabled(conflict)).toBe(true);
    expect(isMailNotEnabled(reconnect)).toBe(true);
    expect(isMailNotEnabled(inFlight)).toBe(false);
    expect(isMailNotEnabled(other)).toBe(false);
    expect(isMailNotEnabled(new Error('x'))).toBe(false);
  });
});

describe('isSendUncertain409', () => {
  const conflict = (extra: Record<string, unknown> = {}) =>
    new ApiError({
      kind: 'conflict',
      status: 409,
      code: 'conflict',
      problem: {
        type: 'https://wrapt.example/problems/conflict',
        title: 'Conflict',
        status: 409,
        code: 'conflict',
        ...extra,
      },
    });
  it('is true for in_flight and for the platform replay refusal of a completed key', () => {
    expect(isSendUncertain409(conflict({ reason: 'in_flight' }))).toBe(true);
    expect(isSendUncertain409(conflict({ completed_status: 201 }))).toBe(true);
  });
  it('is false for the reconnect and key-reuse reasons and for other errors', () => {
    expect(isSendUncertain409(conflict({ reason: 'mail_not_enabled' }))).toBe(false);
    expect(isSendUncertain409(conflict({ reason: 'reconnect_needed' }))).toBe(false);
    expect(isSendUncertain409(conflict({ reason: 'idempotency_key_reused' }))).toBe(false);
    expect(isSendUncertain409(new Error('x'))).toBe(false);
  });
});

describe('failedText', () => {
  it('tells the person to check Sent after an unknown outcome', () => {
    expect(failedText('unknown_outcome')).toContain('Sent folder');
    expect(failedText('provider_rejected')).not.toContain('Sent folder');
    expect(failedText(undefined)).not.toContain('Sent folder');
  });
});
