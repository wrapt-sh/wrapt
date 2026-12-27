/**
 * API errors (ADR-0004 problem+json, ADR-0025 HTTP classification).
 *
 * `toApiError` turns an openapi-fetch result (or a thrown fetch failure) into an `ApiError`
 * whose `kind` tells the UI what to do; `unwrap` returns `data` or throws that error.
 */

/** An RFC 9457 problem document as the Wrapt API sends it (ADR-0004). */
export interface ProblemDocument {
  type: string;
  title: string;
  status: number;
  code: string;
  detail?: string;
  instance?: string;
  request_id?: string;
  /** A service's stable code (an extension member), for example `provider_rejected`. */
  reason?: string;
  /** On `410 moved`: the new address of this Wrapt (OV4f). */
  moved_to?: string;
  /** On `410 moved`: when the copy on the old computer is deleted (RFC 3339). */
  fallback_delete_at?: string;
  /** On `410 moved`: whether the new server confirmed the move. */
  commit_acked?: boolean;
  /** On the platform's replay refusal (`409 conflict`): the status the completed request had. */
  completed_status?: number;
  current_version?: number;
  /** The entity's current representation on `412 version_conflict`, when readable. */
  current?: unknown;
  errors?: { pointer?: string; code: string; message?: string }[];
}

/** What the UI does with an error. `offline` and `maintenance` come from the write guard. */
export type ApiErrorKind =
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
  | 'maintenance';

/** Whether a value has the shape of a problem document. */
export function isProblemDocument(x: unknown): x is ProblemDocument {
  if (typeof x !== 'object' || x === null) return false;
  const p = x as Record<string, unknown>;
  return typeof p.code === 'string' && typeof p.status === 'number';
}

const RETRYABLE: ReadonlySet<ApiErrorKind> = new Set(['rate_limited', 'server', 'network']);

/** Constructor input of `ApiError`. */
export interface ApiErrorInit {
  kind: ApiErrorKind;
  /** HTTP status; 0 when there was no response. */
  status: number;
  code?: string;
  problem?: ProblemDocument;
  retryAfterMs?: number;
  message?: string;
  cause?: unknown;
}

/** A failed API call. */
export class ApiError extends Error {
  readonly kind: ApiErrorKind;
  readonly status: number;
  readonly code: string | undefined;
  readonly problem: ProblemDocument | undefined;
  readonly retryAfterMs: number | undefined;

  constructor(init: ApiErrorInit) {
    super(
      init.message ?? init.problem?.detail ?? init.problem?.title ?? init.code ?? init.kind,
      init.cause === undefined ? undefined : { cause: init.cause },
    );
    this.name = 'ApiError';
    this.kind = init.kind;
    this.status = init.status;
    this.code = init.code ?? init.problem?.code;
    this.problem = init.problem;
    this.retryAfterMs = init.retryAfterMs;
  }

  /** Whether a mutation carrying an `Idempotency-Key` may be retried (429, 5xx, network). */
  get retryable(): boolean {
    return RETRYABLE.has(this.kind);
  }

  /** The write guard's error while the browser is offline. Never retried. */
  static offline(): ApiError {
    return new ApiError({ kind: 'offline', status: 0, message: 'Offline' });
  }

  /** The write guard's error during read-only maintenance. Never retried. */
  static maintenance(message?: string): ApiError {
    return new ApiError({
      kind: 'maintenance',
      status: 0,
      message:
        message === undefined ? 'Read-only maintenance' : `Read-only maintenance: ${message}`,
    });
  }
}

/** Seconds or an HTTP date of a `Retry-After` header, as milliseconds; `undefined` if unreadable. */
export function parseRetryAfter(
  value: string | null,
  now: number = Date.now(),
): number | undefined {
  if (value === null) return undefined;
  const v = value.trim();
  if (/^\d+$/.test(v)) return Number(v) * 1000;
  const at = Date.parse(v);
  return Number.isNaN(at) ? undefined : Math.max(0, at - now);
}

function kindOf(status: number, code: string | undefined): ApiErrorKind {
  if (status === 401) return 'unauthenticated';
  if (status === 403) return code === 'step_up_required' ? 'step_up_required' : 'forbidden';
  if (status === 404) return 'not_found';
  if (status === 412 || code === 'version_conflict') return 'version_conflict';
  if (code === 'proposal_stale') return 'proposal_stale';
  if (code === 'suggestion_edited') return 'suggestion_edited';
  if (status === 409) return 'conflict';
  if (status === 429) return 'rate_limited';
  if (status >= 500) return 'server';
  return 'validation';
}

/** The openapi-fetch result fields `toApiError` and `unwrap` read. */
export interface FetchResultLike<T = unknown> {
  data?: T | undefined;
  error?: unknown;
  response: Response;
}

function isResultLike(x: unknown): x is FetchResultLike {
  return (
    typeof x === 'object' &&
    x !== null &&
    (x as { response?: unknown }).response instanceof Response
  );
}

/**
 * Converts a failed openapi-fetch result, or whatever `fetch` threw, to an `ApiError`. A
 * `TypeError` or any other thrown value is a `network` error.
 */
export function toApiError(input: unknown): ApiError {
  if (input instanceof ApiError) return input;
  if (isResultLike(input)) {
    const { response, error } = input;
    const problem = isProblemDocument(error) ? error : undefined;
    const code = problem?.code;
    const retryAfterMs = parseRetryAfter(response.headers.get('Retry-After'));
    return new ApiError({
      kind: kindOf(response.status, code),
      status: response.status,
      ...(code === undefined ? {} : { code }),
      ...(problem === undefined ? {} : { problem }),
      ...(retryAfterMs === undefined ? {} : { retryAfterMs }),
      ...(problem === undefined ? { message: `HTTP ${String(response.status)}` } : {}),
    });
  }
  return new ApiError({
    kind: 'network',
    status: 0,
    message: input instanceof Error ? input.message : 'Network error',
    cause: input,
  });
}

/** Returns `data` of a successful result (`undefined` for 204) or throws an `ApiError`. */
export function unwrap<T>(result: FetchResultLike<T>): T {
  if (result.error !== undefined || !result.response.ok) throw toApiError(result);
  return result.data as T;
}

/** Whether a response forbids storing it (`Cache-Control: no-store`, ADR-0021 §4). */
export function isNoStore(response: Response): boolean {
  const cc = response.headers.get('Cache-Control');
  if (cc === null) return false;
  return cc.split(',').some((d) => d.trim().toLowerCase() === 'no-store');
}
