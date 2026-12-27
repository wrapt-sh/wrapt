import {
  newIdempotencyKey,
  ApiError,
  isProblemDocument,
  unwrap,
  type FetchResultLike,
} from '@wrapt/api-client/query';
import { createApiClient, type Paths } from '@wrapt/api-client/client';
import { withPlatformPaths, type AuthRoute } from '@wrapt/api-client/platform';
import type {
  AdminUser,
  Bootstrap,
  CreatedPat,
  Me,
  Page,
  PatCreate,
  PatSummary,
  PlatformPaths,
  Preferences,
  PreferencesPatchBody,
  Role,
  SessionSummary,
  Visit,
  VisitList,
} from '@wrapt/api-client/platform';
import { sessionStore, type SessionStore } from './session';

/**
 * The app's API surface for the platform endpoints (plan D1, D24, section 4.3).
 *
 * The transport is KR7's `createApiClient` (openapi-fetch over the server's generated `paths`,
 * with the provisional `PlatformPaths` added through `withPlatformPaths`). It sets
 * `Harness-Client`, `X-CSRF-Token` on unsafe methods and the JSON media type; this file adds what
 * its middleware does not: an `Idempotency-Key` on every mutation (kept across retries when
 * given), `application/merge-patch+json` for PATCH, `If-Match`, and the one-shot 401 callback.
 * Requests are `Request` objects with the default `credentials: 'same-origin'`.
 */

/** A path of the generated document, or an unauthenticated `/auth/*` route (not in OpenAPI). */
export type PlatformPath = keyof (Paths & PlatformPaths) | AuthRoute;
export type HttpMethod = 'GET' | 'POST' | 'PATCH' | 'PUT' | 'DELETE';

export interface RequestOptions {
  body?: unknown;
  signal?: AbortSignal | undefined;
  /** Mutations get a fresh key when absent; pass one to keep it across retries. */
  idempotencyKey?: string | undefined;
  /** For `longText` fields only (ADR-0021 §3). */
  ifMatch?: string | undefined;
  /** Overrides the default media type (`application/json`, `application/merge-patch+json` for PATCH). */
  contentType?: string | undefined;
  /** Values for `{name}` segments of the path template. */
  pathParams?: Record<string, string> | undefined;
  /** An array repeats the parameter (`agent=a&agent=b`). */
  query?: Record<string, string | number | readonly string[] | undefined> | undefined;
}

export interface MutationOptions {
  signal?: AbortSignal | undefined;
  idempotencyKey?: string | undefined;
}

export interface ListVisitsParams {
  /** A project's slug or id, or `all` (ADR-0112). */
  project?: string | undefined;
  /** 1 to 50; the server's default is 10. */
  limit?: number | undefined;
  signal?: AbortSignal | undefined;
}

export interface ListUsersParams {
  cursor?: string | undefined;
  limit?: number | undefined;
  signal?: AbortSignal | undefined;
}

export interface PlatformApi {
  /** Low level: the raw result, never throws on an HTTP error status (a network failure throws). */
  request: <T>(
    method: HttpMethod,
    path: PlatformPath,
    options?: RequestOptions,
  ) => Promise<FetchResultLike<T>>;
  getBootstrap: (signal?: AbortSignal) => Promise<Bootstrap>;
  getMe: (signal?: AbortSignal) => Promise<Me>;
  listSessions: (signal?: AbortSignal) => Promise<{ items: SessionSummary[] }>;
  revokeSession: (id: string, options?: MutationOptions) => Promise<void>;
  listTokens: (signal?: AbortSignal) => Promise<{ items: PatSummary[] }>;
  createToken: (body: PatCreate, options?: MutationOptions) => Promise<CreatedPat>;
  revokeToken: (id: string, options?: MutationOptions) => Promise<void>;
  savePreferences: (body: PreferencesPatchBody, options?: MutationOptions) => Promise<Preferences>;
  /** Records that the person opened an entity (`POST /api/v1/me/visits`, home-launchpad HL1). */
  recordVisit: (ref: string, options?: MutationOptions) => Promise<void>;
  /** The person's recent items, newest first (`GET /api/v1/me/visits`). */
  listVisits: (params?: ListVisitsParams) => Promise<VisitList>;
  listUsers: (params?: ListUsersParams) => Promise<Page<AdminUser>>;
  setUserRole: (id: string, role: Role, options?: MutationOptions) => Promise<AdminUser>;
}

export interface AppApiOptions {
  /** Origin prefix of every request; `''` (same origin, relative URLs) in the browser. */
  baseUrl?: string;
  /** The page's release; sent as `Harness-Client: web/<release>`. */
  release: string;
  session?: SessionStore;
  /** Called once, however many requests answer 401 (plan D5). */
  onUnauthenticated?: () => void;
  /**
   * Called once, however many requests answer `403 onboarding_required` (ADR-0109): the person
   * has not finished the first-run checklist, so the page goes to `/welcome`.
   */
  onOnboardingRequired?: () => void;
  /** Tests; defaults to the global `fetch` looked up at call time. */
  fetch?: typeof fetch;
}

const UNSAFE: ReadonlySet<HttpMethod> = new Set(['POST', 'PATCH', 'PUT', 'DELETE']);

type TransportOptions = Required<Pick<AppApiOptions, 'release'>> &
  Pick<AppApiOptions, 'baseUrl' | 'fetch' | 'session'>;

/** The client's `request` for a method and path known only at run time. */
type DynamicRequest = (
  method: HttpMethod,
  path: string,
  init: Record<string, unknown>,
) => Promise<FetchResultLike>;

function makeClient(options: TransportOptions) {
  const session = options.session ?? sessionStore;
  const doFetch = options.fetch ?? ((input, init) => globalThis.fetch(input, init));
  // `Request` needs an absolute URL outside a browser page; same origin is the page's own.
  const pageOrigin = typeof location === 'undefined' ? 'http://localhost' : location.origin;
  const baseUrl = options.baseUrl ?? pageOrigin;
  return withPlatformPaths(
    createApiClient({
      baseUrl,
      fetch: ((request: Request) => doFetch(request)) as typeof globalThis.fetch,
      client: `web/${options.release}`,
      csrfToken: () => session.getState().csrfToken,
    }),
  );
}

/** One HTTP exchange through the generated client; headers the middleware lacks are added here. */
async function transport<T>(
  client: ReturnType<typeof makeClient>,
  method: HttpMethod,
  path: PlatformPath,
  request: RequestOptions,
): Promise<FetchResultLike<T>> {
  const headers: Record<string, string> = {
    Accept: 'application/json, application/problem+json',
  };
  if (UNSAFE.has(method)) {
    headers['Idempotency-Key'] = request.idempotencyKey ?? newIdempotencyKey();
    if (request.ifMatch !== undefined) headers['If-Match'] = request.ifMatch;
  }
  if (request.body !== undefined || method === 'POST' || method === 'PATCH') {
    headers['Content-Type'] =
      request.contentType ??
      (method === 'PATCH' ? 'application/merge-patch+json' : 'application/json');
  }
  const query = Object.fromEntries(
    Object.entries(request.query ?? {}).filter(([, value]) => value !== undefined),
  );
  const send = client.request.bind(client) as unknown as DynamicRequest;
  const result = await send(method, path, {
    headers,
    params: { path: request.pathParams ?? {}, query },
    ...(request.body === undefined ? {} : { body: request.body }),
    ...(request.signal ? { signal: request.signal } : {}),
  });
  if (result.response.ok) return { data: result.data as T | undefined, response: result.response };
  // A non-JSON error body (openapi-fetch keeps the text) is no problem document.
  const error = typeof result.error === 'string' ? {} : (result.error ?? {});
  return { error, response: result.response };
}

function isAbortError(error: unknown): boolean {
  return error instanceof Error && error.name === 'AbortError';
}

/** The app's API over the generated client. */
export function createAppApi(options: AppApiOptions): PlatformApi {
  let unauthenticatedReported = false;
  let onboardingReported = false;
  const client = makeClient(options);
  const request = async <T>(
    method: HttpMethod,
    path: PlatformPath,
    requestOptions: RequestOptions = {},
  ): Promise<FetchResultLike<T>> => {
    let result: FetchResultLike<T>;
    try {
      result = await transport<T>(client, method, path, requestOptions);
    } catch (error) {
      // A cancellation stays one; any other rejection of `fetch` is a transport failure that the
      // mutation retry rule (same Idempotency-Key) must see as `network`.
      if (requestOptions.signal?.aborted === true || isAbortError(error)) throw error;
      throw new ApiError({
        kind: 'network',
        status: 0,
        message: error instanceof Error ? error.message : 'Network request failed',
        cause: error,
      });
    }
    if (result.response.status === 401 && !unauthenticatedReported) {
      unauthenticatedReported = true;
      options.onUnauthenticated?.();
    }
    if (
      result.response.status === 403 &&
      !onboardingReported &&
      isProblemDocument(result.error) &&
      result.error.code === 'onboarding_required'
    ) {
      onboardingReported = true;
      options.onOnboardingRequired?.();
    }
    return result;
  };
  return createApiFromRequest(request);
}

/** The typed methods over any `request` implementation (the real transport or a test double). */
export function createApiFromRequest(request: PlatformApi['request']): PlatformApi {
  const get = async <T>(path: PlatformPath, signal?: AbortSignal): Promise<T> =>
    unwrap(await request<T>('GET', path, { signal }));
  const idParams = (id: string) => ({ id });
  return {
    request,
    getBootstrap: (signal) => get<Bootstrap>('/api/v1/bootstrap', signal),
    getMe: (signal) => get<Me>('/api/v1/me', signal),
    listSessions: (signal) => get<{ items: SessionSummary[] }>('/api/v1/me/sessions', signal),
    revokeSession: async (id, o) => {
      unwrap(
        await request<undefined>('DELETE', '/api/v1/me/sessions/{id}', {
          pathParams: idParams(id),
          ...o,
        }),
      );
    },
    listTokens: (signal) => get<{ items: PatSummary[] }>('/api/v1/me/tokens', signal),
    createToken: async (body, o) =>
      unwrap(await request<CreatedPat>('POST', '/api/v1/me/tokens', { body, ...o })),
    revokeToken: async (id, o) => {
      unwrap(
        await request<undefined>('DELETE', '/api/v1/me/tokens/{id}', {
          pathParams: idParams(id),
          ...o,
        }),
      );
    },
    savePreferences: async (body, o) =>
      unwrap(await request<Preferences>('PATCH', '/api/v1/me/preferences', { body, ...o })),
    recordVisit: async (ref, o) => {
      unwrap(await request<undefined>('POST', '/api/v1/me/visits', { body: { ref }, ...o }));
    },
    listVisits: async ({ project, limit, signal } = {}) =>
      unwrap(
        await request<VisitList>('GET', '/api/v1/me/visits', {
          signal,
          query: { project, limit },
        }),
      ),
    listUsers: async ({ cursor, limit, signal } = {}) =>
      unwrap(
        await request<Page<AdminUser>>('GET', '/api/v1/admin/users', {
          signal,
          query: { cursor, limit },
        }),
      ),
    setUserRole: async (id, role, o) =>
      unwrap(
        await request<AdminUser>('PATCH', '/api/v1/admin/users/{id}', {
          body: { role },
          pathParams: idParams(id),
          ...o,
        }),
      ),
  };
}

/**
 * An API with no server behind it, for default services in tests and stories: every call fails
 * with a `network` error unless a method is overridden.
 */
export function createUnavailableApi(overrides: Partial<PlatformApi> = {}): PlatformApi {
  const base = createApiFromRequest(() =>
    Promise.reject(new ApiError({ kind: 'network', status: 0, message: 'No API in this context' })),
  );
  return { ...base, ...overrides };
}

/** What the stub answers when preferences are saved: the shell module's defaults. */
const STUB_PREFERENCES: Preferences = {
  theme: 'system',
  single_key_shortcuts: true,
  time_zone: null,
  working_days: [1, 2, 3, 4, 5],
  digest_time: '08:30',
  quiet_hours: null,
  // eslint-disable-next-line @typescript-eslint/no-deprecated -- still required in the response until a later package removes it (home-launchpad HL1)
  recent_refs: [],
  notifications: {},
  version: 1,
};

/**
 * The API of tests and stories that need no server: nothing is reachable except saving
 * preferences, which echoes the body (so the account menu's theme change has nowhere to fail),
 * and the visits, kept in memory (every page the shell opens records one).
 */
export function createStubApi(overrides: Partial<PlatformApi> = {}): PlatformApi {
  const visits: Visit[] = [];
  return createUnavailableApi({
    savePreferences: (body) =>
      Promise.resolve({ ...STUB_PREFERENCES, theme: body.theme ?? STUB_PREFERENCES.theme }),
    recordVisit: (ref) => {
      const at = visits.findIndex((v) => v.ref === ref);
      if (at >= 0) visits.splice(at, 1);
      visits.unshift({ ref, visited_at: new Date().toISOString() });
      return Promise.resolve();
    },
    listVisits: ({ limit = 10 } = {}) => Promise.resolve({ items: visits.slice(0, limit) }),
    ...overrides,
  });
}
