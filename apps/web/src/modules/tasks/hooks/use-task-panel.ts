import { listRows } from '@wrapt/api-client/query';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect } from 'react';
import { seedQuery } from '@/shell/sdk';
import { taskListQuery, taskQuery, taskWatchQuery } from '../api';
import type { Task, TaskSummary } from '../types';

export function isFullTask(task: TaskSummary): task is Task {
  return 'description_rev' in task && 'visibility' in task && 'custom' in task;
}

export function useTaskPanel(key: string) {
  const client = useQueryClient();
  const entity = useQuery({
    ...taskQuery(key),
    placeholderData: () => {
      for (const [, data] of client.getQueriesData({
        queryKey: taskListQuery().queryKey.slice(0, 3),
      })) {
        const row = listRows(data).find(
          (row) => typeof row === 'object' && row !== null && 'key' in row && row.key === key,
        );
        // A summary is deliberately partial; the panel checks full-only fields before use.
        if (row) return row as Task;
      }
      return undefined;
    },
  });
  // The watch query reads the same task so collection changes refresh aggregates. It starts from
  // the entity read instead of asking the server for the same task a second time (PF-30).
  const watchOptions = taskWatchQuery(key);
  const seeded = client.getQueryData(watchOptions.queryKey) !== undefined;
  const loaded = entity.isSuccess && !entity.isPlaceholderData ? entity.data : undefined;
  useEffect(() => {
    if (loaded && !seeded) {
      seedQuery(client, watchOptions.queryKey, { items: [loaded], next_cursor: null });
    }
  }, [client, loaded, seeded, watchOptions.queryKey]);
  const watch = useQuery({ ...watchOptions, enabled: seeded });
  return {
    ...entity,
    error: entity.error ?? watch.error,
    retry: () => Promise.all([entity.refetch(), watch.refetch()]),
  };
}
