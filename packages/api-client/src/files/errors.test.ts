import { describe, expect, it } from 'vitest';
import { ApiError } from '../query/index.ts';
import { toUploadError, UploadError } from './errors.ts';

describe('typed upload errors (E1)', () => {
  it.each([
    [413, 'too_large'],
    [422, 'quarantined'],
    [403, 'forbidden'],
    [404, 'expired'],
    [410, 'expired'],
    [500, 'server'],
  ] as const)('maps HTTP %i to %s', (status, kind) => {
    const cause = new ApiError({ kind: 'validation', status, message: 'A fictional error' });
    expect(toUploadError(cause, 'upload-1')).toMatchObject({
      name: 'UploadError',
      kind,
      status,
      uploadId: 'upload-1',
      cause,
    });
  });

  it('maps a size validation error to too_large', () => {
    const error = new ApiError({
      kind: 'validation',
      status: 422,
      problem: {
        type: '/problems/validation_failed',
        title: 'Invalid',
        status: 422,
        code: 'validation_failed',
        errors: [{ pointer: '/size', code: 'too_large' }],
      },
    });
    expect(toUploadError(error).kind).toBe('too_large');
  });

  it('maps fetch and SDK network failures', () => {
    expect(toUploadError(new TypeError('Connection lost')).kind).toBe('network');
    expect(toUploadError(new ApiError({ kind: 'network', status: 0 })).kind).toBe('network');
  });

  it('maps AbortError and preserves an existing typed error', () => {
    expect(toUploadError(new DOMException('Canceled', 'AbortError')).kind).toBe('aborted');
    const error = new UploadError('quarantined');
    expect(toUploadError(error)).toBe(error);
  });

  it('preserves failure details, while expiry always explains how to recover', () => {
    expect(
      toUploadError(new ApiError({ kind: 'forbidden', status: 403, message: 'Owner is read only' }))
        .message,
    ).toBe('Owner is read only');
    expect(new UploadError('expired').message).toContain('Upload again');
  });
});
