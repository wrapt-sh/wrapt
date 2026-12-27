import { useQueries } from '@tanstack/react-query';
import { parentRefsQuery } from '../api';
import type { GroupKey, TaskSummary } from '../types';

/** Resolve visible parents independently of the loaded rows, at most 100 refs per batch. */
export function useParentTitles(
  keys: readonly GroupKey[],
): readonly Pick<TaskSummary, 'key' | 'title'>[] {
  const sorted = [...new Set(keys.filter((key): key is string => typeof key === 'string'))].sort();
  const batches = Array.from({ length: Math.ceil(sorted.length / 100) }, (_, i) =>
    sorted.slice(i * 100, (i + 1) * 100),
  );
  const queries = useQueries({ queries: batches.map(parentRefsQuery) });
  return queries.flatMap(({ data }) =>
    (data?.items ?? []).flatMap((ref) =>
      ['active', 'archived', 'merged'].includes(ref.state) && ref.title !== null
        ? [{ key: ref.ref, title: ref.title }]
        : [],
    ),
  );
}
