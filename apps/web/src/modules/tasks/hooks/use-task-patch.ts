import { toApiError } from '@wrapt/api-client/query';
import { useRef, useState } from 'react';
import {
  invalidateQueries,
  useOptimisticPatch,
  type PatchFields,
  type PatchMutationOptions,
} from '@/shell/sdk';
import { invalidateTasks, labelsQuery, patchTask } from '../api';
import type { TaskSummary, Task } from '../types';
import type { FieldErrors } from '../components/DetailsFields';

export function useTaskPatch(
  task: TaskSummary,
  onCommitted?: (task: Task, body: Record<string, unknown>) => void,
) {
  const [errors, setErrors] = useState<FieldErrors>({});
  const parents = useRef(new Set<string>());
  const patch = useOptimisticPatch<Task>(task.key, {
    module: 'tasks',
    collection: 'tasks',
    patch: async (body, { idempotencyKey }) => {
      const result = await patchTask(task.key, body, idempotencyKey);
      if (result.error) {
        const fields: Record<string, string> = {};
        for (const field of toApiError(result).problem?.errors ?? [])
          if (field.pointer) fields[field.pointer] = field.message ?? 'The value is invalid.';
        setErrors((previous) => ({ ...previous, ...fields }));
      } else {
        setErrors((previous) =>
          Object.fromEntries(
            Object.entries(previous).filter(
              ([pointer]) =>
                !Object.keys(body).some((key) =>
                  key === 'custom' && typeof body.custom === 'object' && body.custom !== null
                    ? pointer.startsWith('/custom/') && Object.hasOwn(body.custom, pointer.slice(8))
                    : pointer === `/${key}`,
                ),
            ),
          ),
        );
        if ('labels' in body)
          void invalidateQueries({ queryKey: labelsQuery().queryKey, exact: true });
        if ('parent' in body) void invalidateTasks([...parents.current]);
        if (result.data) onCommitted?.(result.data, body);
      }
      return result;
    },
  });
  return {
    ...patch,
    errors,
    mutate: (fields: PatchFields<Task>, options?: PatchMutationOptions) => {
      if ('parent' in fields) {
        if (task.parent) parents.current.add(task.parent);
        if (typeof fields.parent === 'string') parents.current.add(fields.parent);
      }
      patch.mutate(fields, options);
    },
  };
}
