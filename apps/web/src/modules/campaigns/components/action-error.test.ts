import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import { ERROR_MESSAGE, guardMessage } from '../model';
import { actionErrorText } from './action-error';

const problem = (status: number, code: string, moduleCode: string, extra = {}) =>
  new ApiError({
    kind: status === 409 ? 'conflict' : 'validation',
    status,
    problem: { type: 'x', title: 'Conflict', status, code, module_code: moduleCode, ...extra },
  } as ConstructorParameters<typeof ApiError>[0]);

describe('actionErrorText reads the module code (CM1 A10)', () => {
  it('names the failed guard of a generic conflict, not just "Conflict"', () => {
    const error = problem(409, 'conflict', 'campaigns.guard_failed', { guard: 'goal' });
    expect(actionErrorText(error)).toBe(guardMessage('goal'));
  });

  it('uses the words of a known module code', () => {
    expect(actionErrorText(problem(409, 'conflict', 'campaigns.slug_taken'))).toBe(
      ERROR_MESSAGE['campaigns.slug_taken'],
    );
  });

  it('keeps the viewer line for a 403, except for the admin-only code', () => {
    expect(actionErrorText(problem(403, 'forbidden', 'campaigns.agent_unsupported'))).toBe(
      'You can view this campaign but not change it.',
    );
    expect(actionErrorText(problem(403, 'forbidden', 'campaigns.not_admin'))).toBe(
      ERROR_MESSAGE['campaigns.not_admin'],
    );
  });
});
