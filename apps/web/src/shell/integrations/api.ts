import type { Paths } from '@wrapt/api-client/client';
import { ApiError, toApiError, unwrap, type FetchResultLike } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';

type Json<P extends keyof Paths, M extends 'get' | 'post'> =
  Paths[P] extends Record<M, { responses: { 200: { content: { 'application/json': infer R } } } }>
    ? R
    : never;

export type CatalogEntry = Json<'/api/v1/integrations/catalog', 'get'>[number];
/** The email state of a Google user connection (ML1 plan section 3.1), present for those only. */
export type ConnectionEmailState = 'enabled' | 'not_enabled' | 'reconnect_needed';

/** A connection; the generated type carries `email` (ML1a). */
export type Connection = Json<'/api/v1/integrations/connections', 'get'>[number];

/** What the OAuth connect and reconnect answer with `202` (ADR-0015 "As built (SV3b)"), from the generated client. */
export type OAuthStart =
  Paths['/api/v1/integrations/connections:connect']['post']['responses'][202] extends {
    content: { 'application/json': infer R };
  }
    ? R
    : never;

/** A connect or reconnect result: the connection, or where to send the person to sign in. */
export type WriteResult =
  { kind: 'connection'; connection: Connection } | { kind: 'oauth'; start: OAuthStart };

export interface ConnectInput {
  provider: string;
  scope_kind: 'org' | 'user';
  config?: Record<string, unknown>;
  secrets?: Record<string, string>;
  /** Optional capabilities to ask the provider for, for example `['email']` for Gmail sending (ADR-0110). */
  features?: string[];
  /** Where the OAuth return lands the person (a same-origin path). */
  return_to?: string;
}

export interface ReconnectInput {
  config?: Record<string, unknown>;
  secrets?: Record<string, string>;
  features?: string[];
  return_to?: string;
}

function isOAuthStart(value: unknown): value is OAuthStart {
  return (
    typeof value === 'object' &&
    value !== null &&
    typeof (value as { authorize_url?: unknown }).authorize_url === 'string'
  );
}

function result(res: FetchResultLike): WriteResult {
  if (res.error !== undefined || !res.response.ok) throw toApiError(res);
  if (res.response.status === 202 && isOAuthStart(res.data)) {
    return { kind: 'oauth', start: res.data };
  }
  return { kind: 'connection', connection: res.data as Connection };
}

/** The raw reads: the query factories unwrap them (and keep `no-store` out of persistence). */
export const fetchCatalog = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<CatalogEntry[]>('GET', '/api/v1/integrations/catalog', { signal });

export const fetchConnections = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<Connection[]>('GET', '/api/v1/integrations/connections', { signal });

export async function connect(
  api: PlatformApi,
  body: ConnectInput,
  idempotencyKey: string,
): Promise<WriteResult> {
  return result(
    await api.request('POST', '/api/v1/integrations/connections:connect', {
      body,
      idempotencyKey,
    }),
  );
}

export async function reconnect(
  api: PlatformApi,
  id: string,
  body: ReconnectInput,
  idempotencyKey: string,
): Promise<WriteResult> {
  return result(
    await api.request('POST', '/api/v1/integrations/connections/{id}:connect', {
      pathParams: { id },
      body,
      idempotencyKey,
    }),
  );
}

export async function disconnect(
  api: PlatformApi,
  id: string,
  idempotencyKey: string,
): Promise<Connection> {
  return unwrap(
    await api.request<Connection>('POST', '/api/v1/integrations/connections/{id}:disconnect', {
      pathParams: { id },
      idempotencyKey,
    }),
  );
}

/** The problem's `reason` extension member (the service's stable code), when there is one. */
export function problemReason(error: unknown): string | undefined {
  if (!(error instanceof ApiError)) return undefined;
  return error.problem?.reason;
}
