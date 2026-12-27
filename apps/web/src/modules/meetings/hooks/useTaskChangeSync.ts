import { parseQueryKey } from '@wrapt/api-client/query';
import { useQueryClient } from '@tanstack/react-query';
import { useEffect } from 'react';
import { invalidateMeetingActionItems, isMeetingsQuery } from '../invalidation';

/** The `task_ref`s of the suggestions that the meetings in the cache still show as waiting. */
function waitingSuggestions(queryClient: ReturnType<typeof useQueryClient>): Set<string> {
  const refs = new Set<string>();
  const collect = (item: unknown): void => {
    if (typeof item !== 'object' || item === null) return;
    const { state, task_ref: ref } = item as { state?: unknown; task_ref?: unknown };
    if (state === 'suggested' && typeof ref === 'string') refs.add(ref);
  };
  for (const [, data] of queryClient.getQueriesData({ predicate: isMeetingsQuery })) {
    if (typeof data !== 'object' || data === null) continue;
    const record = data as { action_items?: unknown; items?: unknown };
    for (const list of [record.action_items, record.items])
      if (Array.isArray(list)) list.forEach(collect);
  }
  return refs;
}

/**
 * Meetings reads again when Tasks decides a suggestion the screens show as waiting (Accept or
 * Dismiss in Tasks' own panel, which Meetings opens through the shell and cannot see into). The
 * task's copy in the cache is what changes: when one that a waiting action item points at is no
 * longer a suggestion, the lists, the meetings and the counts of Meetings are read again. The
 * server's live frames do the same for changes made elsewhere.
 */
export function useTaskChangeSync(): void {
  const queryClient = useQueryClient();
  useEffect(
    () =>
      queryClient.getQueryCache().subscribe((event) => {
        if (event.type !== 'updated' || event.action.type !== 'success') return;
        const key = parseQueryKey(event.query.queryKey as readonly unknown[]);
        if (key?.module !== 'tasks' || key.kind !== 'entity') return;
        const status = (event.query.state.data as { status?: unknown } | undefined)?.status;
        if (typeof status !== 'string' || status === 'suggested') return;
        if (!waitingSuggestions(queryClient).has(key.ref)) return;
        void invalidateMeetingActionItems();
      }),
    [queryClient],
  );
}
