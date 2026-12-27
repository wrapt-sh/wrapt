import { useOptimisticPatch } from '@/shell/sdk';
import { moveTask } from '../api';
import { moveWithAnchors } from '../query/rank';
import type { TaskSummary, TaskStatus } from '../types';

/** The mutation's target key is fixed by the mounted per-task controller. */
export function useTaskMove(task: TaskSummary) {
  const patch = useOptimisticPatch<TaskSummary>(task.key, {
    module: 'tasks',
    collection: 'tasks',
    patch: (body, { idempotencyKey }) => moveTask(task.key, body, idempotencyKey),
  });
  return {
    ...patch,
    move: (
      status: TaskStatus,
      after: TaskSummary | undefined,
      before: TaskSummary | undefined,
      manual: boolean,
    ) => {
      const move = moveWithAnchors(
        status,
        { ...(after ? { after } : {}), ...(before ? { before } : {}) },
        manual,
      );
      patch.mutate(move.fields, { body: { ...move.body } });
    },
  };
}
