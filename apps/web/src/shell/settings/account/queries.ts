import type { PlatformApi } from '@/data/api';
import { auxQueryOptions } from '@/data/bound-queries';
import {
  fetchPasswordStatus,
  fetchSignInMethods,
  type PasswordStatus,
  type SignInMethods,
} from './api';

/**
 * My account reads (ADR-0120). Always re-read on a visit: a password change, a link and an
 * unlink happen outside the page too. Keys: `['shell','aux','account-password']` and
 * `['shell','aux','account-methods']`.
 */
export const passwordStatusQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<PasswordStatus>({
    module: 'shell',
    name: 'account-password',
    fetch: (signal) => fetchPasswordStatus(api, signal),
  }),
  staleTime: 0,
});

export const signInMethodsQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<SignInMethods>({
    module: 'shell',
    name: 'account-methods',
    fetch: (signal) => fetchSignInMethods(api, signal),
  }),
  staleTime: 0,
});
