import { listRows } from '@wrapt/api-client/query';
import { useQueryClient } from '@tanstack/react-query';
import type { TaskSummary } from '../types';

/** Parent titles may already be loaded in another list or in a task panel. Never fetch per group. */
export function useKnownTasks(
  rows: readonly TaskSummary[],
): readonly Pick<TaskSummary, 'key' | 'title'>[] {
  const client = useQueryClient();
  return [
    ...rows,
    ...client
      .getQueriesData({ predicate: (query) => query.queryKey[0] === 'tasks' })
      .flatMap(([, data]) =>
        typeof data === 'object' && data !== null && 'key' in data ? [data] : listRows(data),
      )
      .filter(
        (row): row is Pick<TaskSummary, 'key' | 'title'> =>
          typeof row === 'object' && row !== null && 'key' in row && 'title' in row,
      ),
  ];
}
