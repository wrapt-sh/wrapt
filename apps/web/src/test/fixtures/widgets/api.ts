/**
 * The widget fixture module's REST calls, over `fetch` (KR7's typed client is not merged yet).
 * Same headers as the app's transport: `Harness-Client`, `X-CSRF-Token` and `Idempotency-Key` on
 * unsafe methods, merge-patch media type. Results are `FetchResultLike`, like the typed client's.
 */
import { newIdempotencyKey, type FetchResultLike } from '@wrapt/api-client/query';
import { sessionStore } from '@/data/session';
import type { Widget, WidgetList, WidgetPatch } from './types';

export interface WidgetsApi {
  list: (signal?: AbortSignal) => Promise<FetchResultLike<WidgetList>>;
  get: (key: string, signal?: AbortSignal) => Promise<FetchResultLike<Widget>>;
  patch: (
    key: string,
    body: WidgetPatch,
    options: { idempotencyKey?: string | undefined; ifMatch?: string | undefined },
  ) => Promise<FetchResultLike<Widget>>;
  /** `GET /api/v1/widgets/summary`: always answered with `Cache-Control: no-store` by the mock. */
  counters: (signal?: AbortSignal) => Promise<FetchResultLike<{ total: number; version: number }>>;
}

async function readJson(response: Response): Promise<unknown> {
  const text = await response.text();
  if (text === '') return undefined;
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return undefined;
  }
}

/** `fetchImpl` defaults to the global `fetch`, looked up at call time. */
export function createWidgetsApi(fetchImpl?: typeof fetch): WidgetsApi {
  const call = async <T>(
    method: 'GET' | 'PATCH',
    path: string,
    init: {
      body?: unknown;
      signal?: AbortSignal | undefined;
      key?: string | undefined;
      ifMatch?: string | undefined;
    } = {},
  ): Promise<FetchResultLike<T>> => {
    const headers = new Headers({ Accept: 'application/json, application/problem+json' });
    if (method === 'PATCH') {
      const csrf = sessionStore.getState().csrfToken;
      if (csrf !== undefined) headers.set('X-CSRF-Token', csrf);
      headers.set('Idempotency-Key', init.key ?? newIdempotencyKey());
      headers.set('Content-Type', 'application/merge-patch+json');
      if (init.ifMatch !== undefined) headers.set('If-Match', init.ifMatch);
    }
    const doFetch = fetchImpl ?? ((input, i) => globalThis.fetch(input, i));
    const response = await doFetch(path, {
      method,
      headers,
      ...(init.body === undefined ? {} : { body: JSON.stringify(init.body) }),
      credentials: 'same-origin',
      ...(init.signal ? { signal: init.signal } : {}),
    });
    const parsed = await readJson(response);
    if (response.ok) return { data: parsed as T, response };
    return { error: parsed ?? {}, response };
  };
  return {
    list: (signal) => call<WidgetList>('GET', '/api/v1/widgets', { signal }),
    get: (key, signal) =>
      call<Widget>('GET', `/api/v1/widgets/${encodeURIComponent(key)}`, { signal }),
    patch: (key, body, { idempotencyKey, ifMatch }) =>
      call<Widget>('PATCH', `/api/v1/widgets/${encodeURIComponent(key)}`, {
        body,
        key: idempotencyKey,
        ifMatch,
      }),
    counters: (signal) =>
      call<{ total: number; version: number }>('GET', '/api/v1/widgets/summary', { signal }),
  };
}
