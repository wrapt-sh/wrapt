import type { ProblemDocument } from '@wrapt/api-client/query';
import { HttpResponse } from 'msw';
import type { MockUser } from './fixtures';
import { currentMockSession, mockState, mockUserOf, type MockSession } from './state';

export function problem(
  status: number,
  code: string,
  title = code,
  extra: Partial<ProblemDocument> = {},
) {
  return HttpResponse.json(
    { type: `https://wrapt.example/problems/${code}`, title, status, code, ...extra },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );
}

export interface Authed {
  session: MockSession;
  user: MockUser;
}
export function authenticate(): Authed | Response {
  const session = currentMockSession();
  const user = session ? mockUserOf(session.userId) : undefined;
  return session && user
    ? { session, user }
    : problem(401, 'unauthenticated', 'Sign in to continue');
}
export function authenticateUnsafe(request: Request): Authed | Response {
  const auth = authenticate();
  if (auth instanceof Response) return auth;
  return request.headers.get('X-CSRF-Token') === auth.session.csrfToken
    ? auth
    : problem(403, 'forbidden');
}
export function roleOf(auth: Authed) {
  return mockState.users.find((u) => u.id === auth.user.user.id)?.role ?? auth.user.role;
}
export function object(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}
export async function jsonBody(request: Request): Promise<Record<string, unknown> | Response> {
  const body: unknown = await request.json().catch(() => null);
  return object(body) ? body : problem(422, 'validation_failed');
}
export function expectedVersion(request: Request, body?: unknown): number | undefined | Response {
  const header = request.headers.get('If-Match');
  if (header !== null && !/^"[1-9]\d*"$/.test(header))
    return problem(422, 'validation_failed', 'Invalid If-Match');
  const fromHeader = header === null ? undefined : Number(header.slice(1, -1));
  if (body != null && (!Number.isSafeInteger(body) || Number(body) < 1))
    return problem(422, 'validation_failed', 'Invalid expected_version');
  if (fromHeader !== undefined && body != null && fromHeader !== body)
    return problem(422, 'validation_failed', 'If-Match and expected_version disagree');
  return fromHeader ?? (body == null ? undefined : Number(body));
}
export function versionConflict(current: { version: number }): Response {
  return problem(412, 'version_conflict', 'This changed since it was read', {
    current_version: current.version,
    current,
  });
}
export const etag = (version: number) => ({ ETag: `"${String(version)}"` });

export function listParams(
  request: Request,
  keys: readonly string[],
  /** Keys that may repeat (`agent=claude&agent=codex`). */
  repeatable: readonly string[] = [],
): URLSearchParams | Response {
  const params = new URL(request.url).searchParams;
  const seen = new Set<string>();
  for (const [key] of params) {
    if (!keys.includes(key) || (seen.has(key) && !repeatable.includes(key)))
      return problem(422, 'invalid_query', `Invalid query parameter ${key}`);
    seen.add(key);
  }
  return params;
}
export function pageLimit(params: URLSearchParams): number | Response {
  const raw = params.get('limit');
  const n = raw === null ? 50 : /^\d+$/.test(raw) ? Number(raw) : NaN;
  return Number.isInteger(n) && n >= 1 && n <= 200
    ? n
    : problem(422, 'invalid_query', 'limit must be from 1 to 200');
}
export function encodeCursor(value: unknown): string {
  return btoa(JSON.stringify(value)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
}
export function decodeCursor(value: string): unknown {
  try {
    return JSON.parse(atob(value.replaceAll('-', '+').replaceAll('_', '/'))) as unknown;
  } catch {
    return undefined;
  }
}

function fingerprint(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(fingerprint).join(',')}]`;
  if (object(value))
    return `{${Object.keys(value)
      .sort()
      .map((key) => `${JSON.stringify(key)}:${fingerprint(value[key])}`)
      .join(',')}}`;
  return value === undefined ? 'undefined' : JSON.stringify(value);
}
/** Successful responses are retained per user, endpoint and key, independently of later writes. */
export function idempotencyStore() {
  const stored = new Map<string, { body: string; response: Response }>();
  const pending = new Map<string, Promise<void>>();
  const keyFor = (request: Request, user: string) =>
    `${user}:${request.method}:${new URL(request.url).pathname}:${request.headers.get('Idempotency-Key') ?? ''}`;
  return {
    /** Reserve the key before the first await in a write, so simultaneous retries also execute once. */
    async lock(request: Request, user: string): Promise<() => void> {
      if (!request.headers.has('Idempotency-Key')) return () => undefined;
      const key = keyFor(request, user),
        previous = pending.get(key);
      let release: () => void = () => undefined;
      const current = new Promise<void>((resolve) => {
        release = resolve;
      });
      pending.set(key, current);
      await previous;
      return () => {
        if (pending.get(key) === current) pending.delete(key);
        release();
      };
    },
    replay(request: Request, user: string, body: unknown): Response | undefined {
      if (!request.headers.has('Idempotency-Key')) return undefined;
      const found = stored.get(keyFor(request, user));
      return found
        ? found.body === fingerprint(body)
          ? found.response.clone()
          : problem(422, 'idempotency_key_reused', 'Idempotency key reused', {
              detail: 'This Idempotency-Key was already used with a different request.',
            })
        : undefined;
    },
    remember(request: Request, user: string, body: unknown, response: Response): Response {
      if (request.headers.has('Idempotency-Key'))
        stored.set(keyFor(request, user), { body: fingerprint(body), response: response.clone() });
      return response;
    },
    clear: () => {
      stored.clear();
      pending.clear();
    },
  };
}
