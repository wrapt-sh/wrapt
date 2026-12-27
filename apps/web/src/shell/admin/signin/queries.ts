import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, infiniteListQueryOptions, invalidateQueries } from '@/data/bound-queries';
import type { InfiniteListQueryOptionsOf } from '@/data/queries';
import {
  fetchProviders,
  fetchSignup,
  type ProviderList,
  type SignupPolicy,
} from '@/shell/setup/panel-api';
import { fetchSignupRequests, type SignupRequest, type SignupRequestPage } from './api';

/**
 * The reads of Admin > Sign-in (ADR-0120). Always read again on a visit: another admin or
 * the API may have changed them. Keys: `['shell','aux','signin-providers']`,
 * `['shell','aux','signin-signup']`; the requests are lists, see `signupRequestsQuery`.
 */
export const providersQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<ProviderList>({
    module: 'shell',
    name: 'signin-providers',
    fetch: (signal) => fetchProviders(api, signal),
  }),
  staleTime: 0,
});

export const signupPolicyQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<SignupPolicy>({
    module: 'shell',
    name: 'signin-signup',
    fetch: (signal) => fetchSignup(api, signal),
  }),
  staleTime: 0,
});

/** The key prefix of every requests list, for invalidation after a decision. */
export const REQUESTS_KEY = ['shell', 'list', 'signin-requests'] as const;

/**
 * Key: `['shell','list','signin-requests',{status}]`. Each status is its own list so that the
 * waiting requests are never hidden behind a page of decided ones; pages are followed with
 * `next_cursor`.
 */
export const signupRequestsQuery = (
  api: PlatformApi,
  status: SignupRequest['status'],
): InfiniteListQueryOptionsOf<SignupRequestPage, string | null> & {
  staleTime: number;
  gcTime: number;
} => ({
  ...infiniteListQueryOptions({
    module: 'shell',
    collection: 'signin-requests',
    params: { status },
    initialPageParam: null as string | null,
    fetch: (cursor, signal) => fetchSignupRequests(api, status, cursor, signal),
    getNextPageParam: (page: SignupRequestPage) => page.next_cursor ?? undefined,
  }),
  staleTime: 0,
  gcTime: 0,
});

/** The providers and the policy follow each other (`verification_available`): read both again. */
export function refreshSignIn(api: PlatformApi): void {
  void invalidateQueries({ queryKey: providersQuery(api).queryKey });
  void invalidateQueries({ queryKey: signupPolicyQuery(api).queryKey });
}

export function refreshRequests(): void {
  void invalidateQueries({ queryKey: REQUESTS_KEY });
}
