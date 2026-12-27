import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import { errorDetail, problemReason } from './errors';

const conflict = (extra: Record<string, unknown>) =>
  new ApiError({
    kind: 'conflict',
    status: 409,
    problem: {
      type: 'about:blank',
      title: 'This cannot be done now',
      status: 409,
      code: 'conflict',
      detail: 'This thread has uncommitted changes.',
      ...extra,
    },
  });

describe('problemReason', () => {
  it('reads the reason extension', () => {
    expect(problemReason(conflict({ reason: 'uncommitted_changes' }))).toBe('uncommitted_changes');
  });

  it('is undefined without one, and for other errors', () => {
    expect(problemReason(conflict({}))).toBeUndefined();
    expect(problemReason(new Error('boom'))).toBeUndefined();
  });
});

describe('errorDetail', () => {
  it('prefers the problem detail', () => {
    expect(errorDetail(conflict({}), 'Try again.')).toBe('This thread has uncommitted changes.');
  });

  it('falls back', () => {
    expect(errorDetail(undefined, 'Try again.')).toBeTypeOf('string');
  });
});
