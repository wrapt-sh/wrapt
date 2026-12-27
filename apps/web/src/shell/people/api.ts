import type { UserSummary, UserSummaryList, UserSummaryPage } from '@wrapt/api-client/platform';
import type { PlatformApi } from '@/data/api';

export type PeopleApi = Pick<PlatformApi, 'request'>;
export type Person = UserSummary;
export type PersonKey = { id: string } | { handle: string };
export interface PeopleSearch {
  q?: string;
  includeInactive?: boolean;
  limit?: number;
  cursor?: string;
}

export function normaliseHandle(handle: string): string {
  return `@${handle.replace(/^@/, '').toLowerCase()}`;
}

/** Directory operations use the caller's ordinary, scoped API client (ID2 D10). */
export function searchPeople(api: PeopleApi, params: PeopleSearch, signal?: AbortSignal) {
  return api.request<UserSummaryPage>('GET', '/api/v1/users', {
    signal,
    query: {
      q: params.q,
      include_inactive:
        params.includeInactive === undefined ? undefined : String(params.includeInactive),
      limit: params.limit,
      cursor: params.cursor,
    },
  });
}
export function getPerson(api: PeopleApi, id: string, signal?: AbortSignal) {
  return api.request<UserSummary>('GET', '/api/v1/users/{id}', { signal, pathParams: { id } });
}
export function batchGetPeople(api: PeopleApi, keys: readonly PersonKey[], signal: AbortSignal) {
  const ids: string[] = [],
    handles: string[] = [];
  for (const key of keys) {
    if ('id' in key) ids.push(key.id);
    else handles.push(normaliseHandle(key.handle));
  }
  return api.request<UserSummaryList>('GET', '/api/v1/users:batchGet', {
    signal,
    query: {
      ids: ids.length ? ids.join(',') : undefined,
      handles: handles.length ? handles.join(',') : undefined,
    },
  });
}
