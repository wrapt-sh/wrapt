import { defaultTopicsFor } from '@wrapt/api-client/realtime';
import { QueryClient, type Query } from '@tanstack/react-query';
import { statusStore, type ConnectionInput } from '@/shell/system/status-store';

function isNonRetryableClientError(error: unknown): boolean {
  if (typeof error !== 'object' || error === null || !('status' in error)) return false;
  const { status } = error;
  // ADR-0025: 429 is retryable together with 5xx; other 4xx are not.
  return typeof status === 'number' && status >= 400 && status < 500 && status !== 429;
}

/**
 * Focus refetch (ADR-0021 §5a, PF-18): a query with a realtime topic is kept fresh by change
 * frames while the socket is live, so a focus event refetches it only when the socket is down
 * (the fallback poll aside) or the query has no topic.
 */
export function refetchOnFocusFor(isLive: () => boolean): (query: Query) => boolean {
  return (query) => !(isLive() && defaultTopicsFor(query.queryKey).length > 0);
}

/**
 * The status store starts as `open` so the banners stay quiet before boot; that default is not a
 * live socket. Only a connection the realtime client wrote (a different object) counts.
 */
const DEFAULT_CONNECTION = statusStore.getState().connection;
export const socketIsLive = (
  connection: ConnectionInput = statusStore.getState().connection,
): boolean => connection !== DEFAULT_CONNECTION && connection.state === 'open';

/** QueryClient with the ADR-0021 defaults this slice needs. */
export function createQueryClient(isLive: () => boolean = socketIsLive): QueryClient {
  return new QueryClient({
    defaultOptions: {
      queries: {
        staleTime: 30_000,
        gcTime: 600_000,
        refetchOnWindowFocus: refetchOnFocusFor(isLive),
        retry: (count, error) => count < 2 && !isNonRetryableClientError(error),
      },
    },
  });
}
