import { describe, expect, expectTypeOf, it } from 'vitest';
import {
  ApiError,
  isNoStore,
  parseRetryAfter,
  toApiError,
  unwrap,
  type ApiErrorKind,
  type ProblemDocument,
} from './errors.ts';

function problem(
  status: number,
  code: string,
  extra: Partial<ProblemDocument> = {},
): ProblemDocument {
  return { type: `/problems/${code}`, title: code, status, code, ...extra };
}

function failed(status: number, body: unknown, headers: Record<string, string> = {}) {
  return { error: body, response: new Response(null, { status, headers }) };
}

describe('toApiError', () => {
  const table: [number, string, ApiErrorKind][] = [
    [401, 'unauthenticated', 'unauthenticated'],
    [403, 'forbidden', 'forbidden'],
    [403, 'step_up_required', 'step_up_required'],
    [404, 'not_found', 'not_found'],
    [409, 'conflict', 'conflict'],
    [409, 'idempotency_in_progress', 'conflict'],
    [409, 'proposal_stale', 'proposal_stale'],
    [409, 'suggestion_edited', 'suggestion_edited'],
    [409, 'revert_conflict', 'conflict'],
    [412, 'version_conflict', 'version_conflict'],
    [400, 'malformed_request', 'validation'],
    [400, 'unknown_field', 'validation'],
    [422, 'validation_failed', 'validation'],
    [422, 'idempotency_key_reused', 'validation'],
    [428, 'precondition_required', 'validation'],
    [429, 'rate_limited', 'rate_limited'],
    [500, 'internal', 'server'],
    [503, 'service_unavailable', 'server'],
  ];

  it.each(table)('maps %i %s to %s', (status, code, kind) => {
    const err = toApiError(failed(status, problem(status, code)));
    expect(err).toBeInstanceOf(ApiError);
    expect(err.kind).toBe(kind);
    expect(err.status).toBe(status);
    expect(err.code).toBe(code);
    expect(err.problem?.code).toBe(code);
  });

  it('classifies by status when the body is not a problem document', () => {
    expect(toApiError(failed(401, undefined)).kind).toBe('unauthenticated');
    expect(toApiError(failed(404, 'nope')).kind).toBe('not_found');
    expect(toApiError(failed(502, '<html>')).kind).toBe('server');
    expect(toApiError(failed(502, '<html>')).code).toBeUndefined();
    expect(toApiError(failed(412, {})).kind).toBe('version_conflict');
  });

  it('keeps the problem payload (current, current_version, errors)', () => {
    const err = toApiError(
      failed(
        412,
        problem(412, 'version_conflict', { current_version: 13, current: { version: 13 } }),
      ),
    );
    expect(err.problem?.current_version).toBe(13);
    expect(err.problem?.current).toEqual({ version: 13 });
  });

  it('reads Retry-After in seconds', () => {
    const err = toApiError(failed(429, problem(429, 'rate_limited'), { 'Retry-After': '3' }));
    expect(err.retryAfterMs).toBe(3000);
    expect(toApiError(failed(500, problem(500, 'internal'))).retryAfterMs).toBeUndefined();
  });

  it('treats a thrown fetch failure as a network error', () => {
    const err = toApiError(new TypeError('Failed to fetch'));
    expect(err.kind).toBe('network');
    expect(err.status).toBe(0);
  });

  it('passes an ApiError through', () => {
    const e = ApiError.offline();
    expect(toApiError(e)).toBe(e);
  });
});

describe('parseRetryAfter', () => {
  it('parses seconds, dates and garbage', () => {
    expect(parseRetryAfter('120')).toBe(120_000);
    expect(parseRetryAfter('0')).toBe(0);
    expect(parseRetryAfter(null)).toBeUndefined();
    expect(parseRetryAfter('soon')).toBeUndefined();
    const now = Date.parse('2026-10-23T10:00:00Z');
    expect(parseRetryAfter('Fri, 23 Oct 2026 10:00:05 GMT', now)).toBe(5000);
    expect(parseRetryAfter('Fri, 23 Oct 2026 09:00:00 GMT', now)).toBe(0);
  });
});

describe('retryability', () => {
  it('retries rate_limited, server and network only', () => {
    const kinds: ApiErrorKind[] = [
      'unauthenticated',
      'forbidden',
      'step_up_required',
      'not_found',
      'conflict',
      'version_conflict',
      'proposal_stale',
      'suggestion_edited',
      'validation',
      'rate_limited',
      'server',
      'network',
      'offline',
      'maintenance',
    ];
    const retryable = kinds.filter((kind) => new ApiError({ kind, status: 0 }).retryable);
    expect(retryable).toEqual(['rate_limited', 'server', 'network']);
  });

  it('offline and maintenance are constructed by the write guard and never retried', () => {
    const o = ApiError.offline();
    const m = ApiError.maintenance('Back in 5 minutes');
    expect(o.kind).toBe('offline');
    expect(o.retryable).toBe(false);
    expect(m.kind).toBe('maintenance');
    expect(m.message).toContain('Back in 5 minutes');
    expect(m.retryable).toBe(false);
  });

  it('the kind union is exactly the documented set', () => {
    expectTypeOf<ApiErrorKind>().toEqualTypeOf<
      | 'unauthenticated'
      | 'forbidden'
      | 'step_up_required'
      | 'not_found'
      | 'conflict'
      | 'version_conflict'
      | 'proposal_stale'
      | 'suggestion_edited'
      | 'validation'
      | 'rate_limited'
      | 'server'
      | 'network'
      | 'offline'
      | 'maintenance'
    >();
  });
});

describe('unwrap', () => {
  it('returns data', () => {
    expect(unwrap({ data: { a: 1 }, response: new Response() })).toEqual({ a: 1 });
  });
  it('returns undefined data on success (204)', () => {
    const value: unknown = unwrap<unknown>({
      data: undefined,
      response: new Response(null, { status: 204 }),
    });
    expect(value).toBeUndefined();
  });
  it('throws an ApiError for an error result', () => {
    expect(() => unwrap(failed(404, problem(404, 'not_found')))).toThrow(ApiError);
  });
});

describe('isNoStore', () => {
  it('detects the no-store directive', () => {
    const r = (cc?: string) =>
      new Response(null, cc === undefined ? {} : { headers: { 'Cache-Control': cc } });
    expect(isNoStore(r('no-store'))).toBe(true);
    expect(isNoStore(r('private, No-Store'))).toBe(true);
    expect(isNoStore(r('max-age=0, no-store, must-revalidate'))).toBe(true);
    expect(isNoStore(r('max-age=60'))).toBe(false);
    expect(isNoStore(r('no-store-ish=1'))).toBe(false);
    expect(isNoStore(r())).toBe(false);
  });
});
