import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import { projectErrorMessage } from './requests';

describe('projectErrorMessage', () => {
  it('says the workspace is being prepared for a 409 projects.isolation_off, not "isolation is off"', () => {
    const error = new ApiError({
      kind: 'conflict',
      status: 409,
      problem: {
        type: 'about:blank',
        title: 'Project isolation is off',
        status: 409,
        code: 'conflict',
        module_code: 'projects.isolation_off',
        detail: 'Project isolation is off',
      } as never,
    });
    expect(projectErrorMessage(error, 'save')).toBe(
      'Projects are still being prepared for this workspace.',
    );
  });

  it('keeps the server words for other conflicts', () => {
    const error = new ApiError({
      kind: 'conflict',
      status: 409,
      problem: {
        type: 'about:blank',
        title: 'Conflict',
        status: 409,
        code: 'conflict',
        module_code: 'projects.slug_taken',
        detail: 'That address is taken.',
      } as never,
    });
    expect(projectErrorMessage(error, 'save')).toBe('That address is taken.');
  });
});
