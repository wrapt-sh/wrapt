import { ApiError } from '@wrapt/api-client/query';
import type { QueryClient } from '@tanstack/react-query';
import { createQueryClient } from '@/query-client';

const MAX_MUTATION_RETRIES = 2;
const RETRYABLE_KINDS: ReadonlySet<string> = new Set(['rate_limited', 'server', 'network']);

/**
 * Whether a failed mutation may be sent again (ADR-0025 table, plan D2): only 429, 5xx and network
 * failures, which carry the same `Idempotency-Key` so the server does the work once. Offline and
 * maintenance (the write guard's errors), and every other 4xx, are final.
 */
export function isRetryableMutationError(error: unknown): boolean {
  return error instanceof ApiError && RETRYABLE_KINDS.has(error.kind);
}

/** TanStack's default delay: 1 s, 2 s, 4 s … capped at 30 s. */
const backoff = (failureCount: number): number => Math.min(1000 * 2 ** failureCount, 30_000);

/**
 * The app's `QueryClient`: the shared query defaults (`@/query-client`) plus the mutation rules.
 * `networkMode: 'always'` keeps TanStack from pausing a mutation while offline; the write guard
 * refuses it instead, so nothing is replayed on reconnection.
 */
export function createAppQueryClient(): QueryClient {
  const client = createQueryClient();
  client.setDefaultOptions({
    ...client.getDefaultOptions(),
    mutations: {
      networkMode: 'always',
      retry: (count, error) => count < MAX_MUTATION_RETRIES && isRetryableMutationError(error),
      retryDelay: (count, error) =>
        error instanceof ApiError && error.retryAfterMs !== undefined
          ? error.retryAfterMs
          : backoff(count),
    },
  });
  return client;
}
