import { useRef } from 'react';
import { invalidateQueries, useOptimisticPatch } from '@/shell/sdk';
import { labelsQuery, patchTask, taskQuery } from '../api';
import type { ApplyProperty } from '../components/pickers/picker-types';
import type { Task, TaskSummary } from '../types';

/**
 * The optimistic patch behind every property change made from a list, board or menu (the keyboard
 * pickers and the context menu share it). `apply` has the pickers' `onApply(fields, body)` shape;
 * a parent change also refreshes the old and new parent's entity.
 */
export function useTaskPropertyPatch(task: TaskSummary) {
  const touchedParents = useRef(new Set<string>());
  const patch = useOptimisticPatch<Task>(task.key, {
    module: 'tasks',
    collection: 'tasks',
    patch: async (body, { idempotencyKey }) => {
      const result = await patchTask(task.key, body, idempotencyKey);
      if (result.data && 'labels' in body)
        void invalidateQueries({ queryKey: labelsQuery().queryKey, exact: true });
      if (result.data && 'parent' in body) {
        await Promise.all(
          [...touchedParents.current].map((parent) =>
            invalidateQueries({ queryKey: taskQuery(parent).queryKey, exact: true }),
          ),
        );
      }
      return result;
    },
  });
  const apply: ApplyProperty = (fields, body) => {
    if ('parent' in fields) {
      if (task.parent) touchedParents.current.add(task.parent);
      if (typeof fields.parent === 'string') touchedParents.current.add(fields.parent);
    }
    patch.mutate(fields, body ? { body: { ...body } } : undefined);
  };
  return { patch, apply };
}
