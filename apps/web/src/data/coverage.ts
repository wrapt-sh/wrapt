import type { QueryKey } from '@tanstack/react-query';

/**
 * What the factories' `queryFn` needs from the realtime client (plan D26). The realtime wiring
 * supplies it (`topicsFor` from the bridge's mapping, the rest from `RealtimeClient`).
 */
export interface Coverage {
  /** Resolves true when every topic is covered, false on timeout; at once when the socket is not open. */
  whenCovered: (topics: readonly string[], options: { timeoutMs: number }) => Promise<boolean>;
  isCovered: (topic: string) => boolean;
  /** The topics a query depends on. */
  topicsFor: (queryKey: QueryKey) => readonly string[];
}

/** No realtime: nothing to wait for and no read counts as covered (so none is persistable). */
export const noCoverage: Coverage = {
  whenCovered: () => Promise.resolve(false),
  isCovered: () => false,
  topicsFor: () => [],
};
