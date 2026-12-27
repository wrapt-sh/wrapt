// The typed REST client (ADR-0004, D17): openapi-fetch over the generated `paths`, plus the
// headers the server expects. No React, router or data-layer code; that is ADR-0021's.
import createClient, { type Middleware } from 'openapi-fetch';
import type { components, paths } from '../generated/schema.ts';

export type Paths = paths;
export type Problem = components['schemas']['Problem'];
export type ErrorCode = components['schemas']['ErrorCode'];

export interface ApiClientOptions {
  /** Origin and optional prefix the `/api/v1/...` paths are appended to. */
  baseUrl: string;
  /** Replaces the global `fetch`; tests pass a fake. */
  fetch?: typeof globalThis.fetch;
  /** Sent as `Harness-Client`, such as `web/1.4.0`. */
  client?: string;
  /** The current CSRF token, read on every unsafe request (ADR-0009). */
  csrfToken?: () => string | undefined;
}

const SAFE_METHODS = new Set(['GET', 'HEAD', 'OPTIONS']);

/** True for a value shaped like an RFC 9457 problem document with Wrapt's `code` member. */
export function isProblem(value: unknown): value is Problem {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return false;
  const v = value as Record<string, unknown>;
  return (
    typeof v['type'] === 'string' &&
    typeof v['title'] === 'string' &&
    typeof v['status'] === 'number' &&
    typeof v['code'] === 'string'
  );
}

/**
 * The client over the server's generated `paths` by default; a test passes another path map (the
 * widgets fixture's) as `P`.
 */
export function createApiClient<P extends object = paths>(options: ApiClientOptions) {
  const { baseUrl, fetch, client, csrfToken } = options;
  const headers: Middleware = {
    onRequest({ request }) {
      if (client !== undefined) request.headers.set('Harness-Client', client);
      if (!SAFE_METHODS.has(request.method.toUpperCase())) {
        const token = csrfToken?.();
        if (token !== undefined) request.headers.set('X-CSRF-Token', token);
        // The server checks CSRF on every unsafe method, including a DELETE with no body.
        if (!request.headers.has('Content-Type')) {
          request.headers.set('Content-Type', 'application/json');
        }
      }
      return request;
    },
  };
  const api = createClient<P>(fetch ? { baseUrl, fetch } : { baseUrl });
  api.use(headers);
  return api;
}

export type ApiClient<P extends object = paths> = ReturnType<typeof createApiClient<P>>;
