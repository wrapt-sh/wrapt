import type { TaskSummary } from '../../types';
import { ParentTaskPicker } from '../ParentTaskPicker';
import type { PickerBaseProps } from './picker-types';
import { useGuardedApply } from './use-guarded-apply';

export interface ParentPickerProps extends PickerBaseProps {
  task: Pick<TaskSummary, 'key' | 'parent'>;
}

/** The task search that sets or clears the parent (the dialog picker's own control, reused). */
export function ParentPicker({ task, onApply }: ParentPickerProps) {
  const { apply, notice } = useGuardedApply(onApply);
  return (
    <div className="p-2">
      <ParentTaskPicker
        value={task.parent ?? null}
        exclude={task.key}
        onChange={(parent) => {
          apply({ parent });
        }}
      />
      {notice}
    </div>
  );
}
