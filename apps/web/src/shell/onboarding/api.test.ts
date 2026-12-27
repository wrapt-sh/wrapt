import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import { missingSteps } from './api';

const problem = (code: string, extra: object = {}) =>
  new ApiError({
    kind: 'conflict',
    status: 409,
    code,
    problem: { type: 'about:blank', title: 'x', status: 409, code, ...extra },
  });

describe('missingSteps', () => {
  it('reads the step ids of a 409 onboarding_incomplete', () => {
    expect(missingSteps(problem('onboarding_incomplete', { missing: ['google', 'acme'] }))).toEqual(
      ['google', 'acme'],
    );
  });

  it('is an empty list when the extension is missing or malformed', () => {
    expect(missingSteps(problem('onboarding_incomplete'))).toEqual([]);
    expect(missingSteps(problem('onboarding_incomplete', { missing: 'google' }))).toEqual([]);
  });

  it('is undefined for any other error', () => {
    expect(missingSteps(problem('conflict'))).toBeUndefined();
    expect(missingSteps(new Error('boom'))).toBeUndefined();
  });
});
